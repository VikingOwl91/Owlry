//! Abstraction over search backends for the UI.
//!
//! In normal mode, the UI talks to the owlry-core daemon via IPC.
//! In dmenu mode, the UI uses a local ProviderManager directly (no daemon).

use crate::client::CoreClient;
use crate::config::Config;
use crate::data::FrecencyStore;
use crate::filter::ProviderFilter;
use crate::ipc::{ProviderDesc, ResultItem};
use crate::providers::{DmenuProvider, Provider};
use crate::providers::{ItemActivation, LaunchItem, ProviderManager, ProviderType};
use futures_channel::oneshot;
use log::{info, warn};
use std::cell::OnceCell;
use std::sync::{Arc, Mutex, mpsc};

/// Parameters needed to run a search query on a background thread.
pub struct QueryParams {
    pub query: String,
    #[allow(dead_code)]
    pub max_results: usize,
    pub modes: Option<Vec<String>>,
    /// Provider-narrowing prefix (e.g. `"smoke"`, `"calc"`). Mirrors the
    /// `prefix` field of [`crate::filter::ParsedQuery`] after `parse_query`
    /// strips the `:foo ` from the entry. Daemon applies it as
    /// `filter.set_prefix` before searching.
    pub prefix: Option<String>,
    pub tag_filter: Option<String>,
}

/// The most results a local search gives. A dmenu list is the caller's own
/// input, and every line of it must be within reach by scrolling, so it is
/// never cut; `max_results` bounds the daemon's providers, and the local
/// fallback for them.
fn local_limit(providers: &ProviderManager, max_results: usize) -> usize {
    if providers.is_dmenu_mode() {
        usize::MAX
    } else {
        max_results
    }
}

/// Result of an async search, sent back to the main thread.
pub struct QueryResult {
    #[allow(dead_code)]
    pub query: String,
    pub items: Vec<LaunchItem>,
}

/// Thread-safe handle to the daemon IPC connection.
pub struct DaemonHandle {
    pub(crate) client: Arc<Mutex<CoreClient>>,
    /// The query worker's inbox, started by the first query.
    queries: OnceCell<mpsc::Sender<Pending>>,
}

/// A query waiting for the worker, and where its answer goes.
type Pending = (QueryParams, oneshot::Sender<QueryResult>);

impl DaemonHandle {
    pub fn new(client: CoreClient) -> Self {
        Self {
            client: Arc::new(Mutex::new(client)),
            queries: OnceCell::new(),
        }
    }

    /// Hands an IPC query to the background worker.
    ///
    /// Returns a `futures_channel::oneshot::Receiver` that resolves with
    /// the `QueryResult` once the worker has asked the daemon. A query
    /// overtaken by a newer one before the worker reached it is never
    /// asked: its receiver resolves as cancelled, which both clients take
    /// as "nothing to show".
    pub fn query_async(&self, params: QueryParams) -> oneshot::Receiver<QueryResult> {
        let (tx, rx) = oneshot::channel();
        let inbox = self.queries.get_or_init(|| {
            let (inbox, queue) = mpsc::channel();
            let client = Arc::clone(&self.client);
            std::thread::spawn(move || answer_queries(&client, &queue));
            inbox
        });
        // The worker only goes when the handle does, with this sender.
        let _ = inbox.send((params, tx));
        rx
    }
}

/// The query worker: asks the daemon for the newest query waiting, until
/// the handle goes. Typing queues a query per pause; only the last one
/// waiting still matters.
fn answer_queries(client: &Mutex<CoreClient>, queue: &mpsc::Receiver<Pending>) {
    while let Ok(first) = queue.recv() {
        let (params, tx) = newest(first, queue);
        let query = params.query.clone();
        let items = ask(client, params);
        let _ = tx.send(QueryResult { query, items });
    }
}

/// `first`, or the last of what else is already waiting in `queue`; the
/// ones passed over are dropped.
fn newest<T>(first: T, queue: &mpsc::Receiver<T>) -> T {
    queue.try_iter().last().unwrap_or(first)
}

/// One query's results from the daemon; none if it fails.
fn ask(client: &Mutex<CoreClient>, params: QueryParams) -> Vec<LaunchItem> {
    let mut c = match client.lock() {
        Ok(c) => c,
        Err(e) => {
            warn!("Failed to lock daemon client: {}", e);
            return Vec::new();
        }
    };
    let effective_query = if let Some(ref tag) = params.tag_filter {
        format!(":tag:{} {}", tag, params.query)
    } else {
        params.query
    };
    match c.query(&effective_query, params.modes, params.prefix) {
        Ok(items) => items.into_iter().map(result_to_launch_item).collect(),
        Err(e) => {
            warn!("IPC query failed: {}", e);
            Vec::new()
        }
    }
}

/// Backend for search operations. Wraps either an IPC client (daemon mode)
/// or a local ProviderManager (dmenu mode).
pub enum SearchBackend {
    /// IPC client connected to owlry-core daemon
    Daemon(DaemonHandle),
    /// Direct local provider manager (dmenu mode only)
    Local {
        providers: Box<ProviderManager>,
        frecency: FrecencyStore,
    },
}

impl SearchBackend {
    /// The backend a UI launch searches: a local dmenu provider when stdin
    /// carries dmenu input, else the daemon (started if needed), else the
    /// built-in providers locally. Shared by every frontend.
    pub fn for_launch(config: &Config) -> SearchBackend {
        // Build backend based on mode
        let dmenu_mode = DmenuProvider::has_stdin_data();

        if dmenu_mode {
            // dmenu mode: local ProviderManager, no daemon
            let mut dmenu = DmenuProvider::new();
            dmenu.enable();
            let core_providers: Vec<Box<dyn Provider>> = vec![Box::new(dmenu)];
            let provider_manager = ProviderManager::new(core_providers, Vec::new());
            let frecency = FrecencyStore::with_config(config.providers.frecency_prune_config());

            SearchBackend::Local {
                providers: Box::new(provider_manager),
                frecency,
            }
        } else {
            // Normal mode: connect to daemon via IPC
            match CoreClient::connect_or_start() {
                Ok(client) => {
                    info!("Connected to owlry-core daemon");
                    SearchBackend::Daemon(DaemonHandle::new(client))
                }
                Err(e) => {
                    warn!(
                        "Failed to connect to daemon ({}), falling back to local providers",
                        e
                    );
                    Self::local_fallback(config)
                }
            }
        }
    }

    /// Create a local backend as fallback when daemon is unavailable.
    ///
    /// Only built-in providers run locally — dmenu mode is the typical use case.
    /// All other providers belong to the daemon (Phase 1 keeps the daemon as the
    /// primary path).
    fn local_fallback(config: &Config) -> SearchBackend {
        use crate::providers::{ApplicationProvider, CommandProvider};

        let core_providers: Vec<Box<dyn Provider>> = vec![
            Box::new(ApplicationProvider::new()),
            Box::new(CommandProvider::new()),
        ];

        let provider_manager = ProviderManager::new(core_providers, Vec::new());
        let frecency = FrecencyStore::with_config(config.providers.frecency_prune_config());

        SearchBackend::Local {
            providers: Box::new(provider_manager),
            frecency,
        }
    }

    /// Build the modes parameter from a ProviderFilter.
    /// When accept_all, returns None so the daemon doesn't restrict to a specific set
    /// (otherwise dynamically loaded plugin types would be filtered out).
    fn build_modes_param(filter: &ProviderFilter) -> Option<Vec<String>> {
        if filter.is_accept_all() {
            None
        } else {
            let modes: Vec<String> = filter
                .enabled_providers()
                .iter()
                .map(|p| p.to_string())
                .collect();
            if modes.is_empty() { None } else { Some(modes) }
        }
    }

    /// Extract the active-prefix parameter for IPC. Mirrors the
    /// `active_prefix` on the local filter so the daemon's filter can be
    /// narrowed identically. `set_prefix` doesn't touch `accept_all` /
    /// `enabled`, so without this the prefix would be silently lost in
    /// translation (task #28).
    fn build_prefix_param(filter: &ProviderFilter) -> Option<String> {
        filter.active_prefix().map(|p| p.to_string())
    }

    /// Search for items matching the query.
    ///
    /// In daemon mode, sends query over IPC. The modes list is derived from
    /// the ProviderFilter's enabled set.
    ///
    /// In local mode, delegates to ProviderManager directly.
    pub fn search(
        &mut self,
        query: &str,
        max_results: usize,
        filter: &ProviderFilter,
        config: &Config,
    ) -> Vec<LaunchItem> {
        match self {
            SearchBackend::Daemon(handle) => {
                let modes_param = Self::build_modes_param(filter);
                let prefix_param = Self::build_prefix_param(filter);
                match handle.client.lock() {
                    Ok(mut client) => match client.query(query, modes_param, prefix_param) {
                        Ok(items) => items.into_iter().map(result_to_launch_item).collect(),
                        Err(e) => {
                            warn!("IPC query failed: {}", e);
                            Vec::new()
                        }
                    },
                    Err(e) => {
                        warn!("Failed to lock daemon client: {}", e);
                        Vec::new()
                    }
                }
            }
            SearchBackend::Local {
                providers,
                frecency,
            } => {
                let max_results = local_limit(providers, max_results);
                let frecency_weight = config.providers.frecency_weight;
                let use_frecency = config.providers.frecency;

                if use_frecency {
                    providers
                        .search_with_frecency(
                            query,
                            max_results,
                            filter,
                            frecency,
                            frecency_weight,
                            None,
                        )
                        .into_iter()
                        .map(|(item, _)| item)
                        .collect()
                } else {
                    providers
                        .search_filtered(query, max_results, filter, None)
                        .into_iter()
                        .map(|(item, _)| item)
                        .collect()
                }
            }
        }
    }

    /// Search with tag filter support.
    pub fn search_with_tag(
        &mut self,
        query: &str,
        max_results: usize,
        filter: &ProviderFilter,
        config: &Config,
        tag_filter: Option<&str>,
    ) -> Vec<LaunchItem> {
        match self {
            SearchBackend::Daemon(handle) => {
                let effective_query = if let Some(tag) = tag_filter {
                    format!(":tag:{} {}", tag, query)
                } else {
                    query.to_string()
                };

                let modes_param = Self::build_modes_param(filter);
                let prefix_param = Self::build_prefix_param(filter);
                match handle.client.lock() {
                    Ok(mut client) => {
                        match client.query(&effective_query, modes_param, prefix_param) {
                            Ok(items) => items.into_iter().map(result_to_launch_item).collect(),
                            Err(e) => {
                                warn!("IPC query failed: {}", e);
                                Vec::new()
                            }
                        }
                    }
                    Err(e) => {
                        warn!("Failed to lock daemon client: {}", e);
                        Vec::new()
                    }
                }
            }
            SearchBackend::Local {
                providers,
                frecency,
            } => {
                let max_results = local_limit(providers, max_results);
                let frecency_weight = config.providers.frecency_weight;
                let use_frecency = config.providers.frecency;

                if use_frecency {
                    providers
                        .search_with_frecency(
                            query,
                            max_results,
                            filter,
                            frecency,
                            frecency_weight,
                            tag_filter,
                        )
                        .into_iter()
                        .map(|(item, _)| item)
                        .collect()
                } else {
                    providers
                        .search_filtered(query, max_results, filter, tag_filter)
                        .into_iter()
                        .map(|(item, _)| item)
                        .collect()
                }
            }
        }
    }

    /// Dispatch async search (daemon mode only).
    /// Returns `Some(Receiver)` if dispatched, `None` for local mode.
    pub fn query_async(
        &self,
        query: &str,
        max_results: usize,
        filter: &ProviderFilter,
        _config: &Config,
        tag_filter: Option<&str>,
    ) -> Option<futures_channel::oneshot::Receiver<QueryResult>> {
        match self {
            SearchBackend::Daemon(handle) => {
                let params = QueryParams {
                    query: query.to_string(),
                    max_results,
                    modes: Self::build_modes_param(filter),
                    prefix: Self::build_prefix_param(filter),
                    tag_filter: tag_filter.map(|s| s.to_string()),
                };
                Some(handle.query_async(params))
            }
            SearchBackend::Local { .. } => None,
        }
    }

    /// Execute a plugin action command. Returns true if handled.
    pub fn execute_plugin_action(&mut self, command: &str) -> bool {
        match self {
            SearchBackend::Daemon(handle) => match handle.client.lock() {
                Ok(mut client) => match client.plugin_action(command) {
                    Ok(handled) => handled,
                    Err(e) => {
                        warn!("IPC plugin_action failed: {}", e);
                        false
                    }
                },
                Err(e) => {
                    warn!("Failed to lock daemon client: {}", e);
                    false
                }
            },
            SearchBackend::Local { providers, .. } => providers.execute_plugin_action(command),
        }
    }

    /// Query submenu actions for a plugin item.
    /// Returns the actions if available.
    pub fn query_submenu_actions(
        &mut self,
        plugin_id: &str,
        data: &str,
    ) -> Option<Vec<LaunchItem>> {
        match self {
            SearchBackend::Daemon(handle) => match handle.client.lock() {
                Ok(mut client) => match client.submenu(plugin_id, data) {
                    Ok(items) if !items.is_empty() => {
                        let actions: Vec<LaunchItem> =
                            items.into_iter().map(result_to_launch_item).collect();
                        Some(actions)
                    }
                    Ok(_) => None,
                    Err(e) => {
                        warn!("IPC submenu query failed: {}", e);
                        None
                    }
                },
                Err(e) => {
                    warn!("Failed to lock daemon client: {}", e);
                    None
                }
            },
            SearchBackend::Local { providers, .. } => {
                providers.query_submenu_actions(plugin_id, data)
            }
        }
    }

    /// Record a launch event for frecency tracking.
    pub fn record_launch(&mut self, item_id: &str, provider: &str) {
        match self {
            SearchBackend::Daemon(handle) => {
                if let Ok(mut client) = handle.client.lock() {
                    if let Err(e) = client.launch(item_id, provider) {
                        warn!("IPC launch notification failed: {}", e);
                    }
                } else {
                    warn!("Failed to lock daemon client for launch");
                }
            }
            SearchBackend::Local { frecency, .. } => {
                frecency.record_launch(item_id);
            }
        }
    }

    /// Whether this backend is in dmenu mode.
    pub fn is_dmenu_mode(&self) -> bool {
        match self {
            SearchBackend::Daemon(_) => false,
            SearchBackend::Local { providers, .. } => providers.is_dmenu_mode(),
        }
    }

    /// Get available provider descriptors from the daemon, or from local manager.
    pub fn available_providers(&mut self) -> Vec<ProviderDesc> {
        match self {
            SearchBackend::Daemon(handle) => match handle.client.lock() {
                Ok(mut client) => match client.providers() {
                    Ok(descs) => descs,
                    Err(e) => {
                        warn!("IPC providers query failed: {}", e);
                        Vec::new()
                    }
                },
                Err(e) => {
                    warn!("Failed to lock daemon client: {}", e);
                    Vec::new()
                }
            },
            SearchBackend::Local { providers, .. } => providers
                .available_providers()
                .into_iter()
                .map(|d| ProviderDesc {
                    id: d.id,
                    name: d.name,
                    prefix: d.prefix,
                    icon: d.icon,
                    position: d.position,
                    tab_label: d.tab_label,
                    search_noun: d.search_noun,
                    kind: d.kind.as_str().to_string(),
                    item_count: d.item_count,
                    backing_program: d.backing_program,
                })
                .collect(),
        }
    }
}

/// Convert an IPC ResultItem to the internal LaunchItem type.
fn result_to_launch_item(item: ResultItem) -> LaunchItem {
    let Ok(provider) = item.provider.parse::<ProviderType>();
    let command = item.command.unwrap_or_default();
    let activation = if item.activation.is_legacy_launch() {
        ItemActivation::from_legacy_command(&command)
    } else {
        item.activation
    };
    LaunchItem {
        id: item.id,
        name: item.title,
        description: if item.description.is_empty() {
            None
        } else {
            Some(item.description)
        },
        icon: if item.icon.is_empty() {
            None
        } else {
            Some(item.icon)
        },
        provider,
        command,
        terminal: item.terminal,
        activation,
        tags: item.tags,
        source: item.source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worker_asks_only_the_newest_waiting_query() {
        let (tx, rx) = mpsc::channel();
        assert_eq!(newest("f", &rx), "f", "nothing else waiting");
        for q in ["fi", "fir", "fire"] {
            tx.send(q).unwrap();
        }
        assert_eq!(newest("f", &rx), "fire");
        assert!(rx.try_recv().is_err(), "the ones passed over are gone");
    }

    #[test]
    fn a_dmenu_list_is_never_cut_to_max_results() {
        let lines = (1..=300).map(|n| format!("line {n}"));
        let dmenu: Box<dyn Provider> = Box::new(DmenuProvider::with_lines(lines));
        let mut backend = SearchBackend::Local {
            providers: Box::new(ProviderManager::new(vec![dmenu], Vec::new())),
            frecency: FrecencyStore::at(std::path::PathBuf::new()),
        };
        let filter = ProviderFilter::all();
        for frecency in [true, false] {
            let mut config = Config::default();
            config.providers.frecency = frecency;
            let all = backend.search("", 100, &filter, &config);
            assert_eq!(all.len(), 300, "empty field, frecency {frecency}");
            assert_eq!(all[0].name, "line 1", "in the input's order");
            assert_eq!(all[299].name, "line 300");
            let some = backend.search_with_tag("line", 100, &filter, &config, None);
            assert_eq!(some.len(), 300, "every match, frecency {frecency}");
        }

        // Anything else local keeps the cap.
        let other = ProviderManager::new(Vec::new(), Vec::new());
        assert_eq!(local_limit(&other, 100), 100);
    }

    #[test]
    fn a_query_passed_over_reaches_its_caller_as_cancelled() {
        use futures_channel::oneshot;
        let (tx, rx) = mpsc::channel();
        let mut callers = Vec::new();
        for q in ["f", "fi", "fir"] {
            let (answer, caller) = oneshot::channel::<()>();
            tx.send((q, answer)).unwrap();
            callers.push(caller);
        }
        let first = rx.recv().unwrap();
        let (q, _answer) = newest(first, &rx);
        assert_eq!(q, "fir");
        let [f, fi, fir] = callers.as_mut_slice() else {
            unreachable!()
        };
        assert!(f.try_recv().is_err(), "the first was passed over");
        assert!(fi.try_recv().is_err(), "so was the second");
        assert_eq!(fir.try_recv(), Ok(None), "the newest still waits");
    }
}
