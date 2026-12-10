use std::collections::HashSet;

#[cfg(feature = "dev-logging")]
use log::debug;

use crate::cli::CliArgs;
use crate::config::{Config, ProvidersConfig};
use crate::providers::ProviderType;

/// Tracks which providers are enabled and handles prefix-based filtering
#[derive(Debug, Clone)]
pub struct ProviderFilter {
    /// Every provider this launch knows about, in the order the user gave it
    /// (`general.tabs`, a profile list, or `--providers`). Fixed at
    /// construction apart from `enable()` appending an unknown provider, so
    /// tab order can't drift as tabs are toggled at runtime.
    order: Vec<ProviderType>,
    /// Which of `order` are currently on. Membership only — `order` owns the
    /// ordering.
    enabled: HashSet<ProviderType>,
    active_prefix: Option<ProviderType>,
    /// When true, `is_active`/`is_enabled` accept any provider type
    /// (unless a prefix narrows the scope). Used by `all()` so that
    /// dynamically loaded plugins are accepted without being listed.
    accept_all: bool,
    /// Whether Tab-cycling past the last tab passes through the mixed "All"
    /// view. False for picker-style profiles, where cycling wraps straight
    /// back to the first tab. Set from `ProfileConfig::show_all_tab`.
    show_all_tab: bool,
}

/// Result of parsing a query for prefix syntax
#[derive(Debug, Clone)]
pub struct ParsedQuery {
    pub prefix: Option<ProviderType>,
    pub tag_filter: Option<String>,
    pub query: String,
}

/// Drop repeats from a user-supplied provider list, keeping the first
/// occurrence so the given order survives. A duplicate in `general.tabs` or a
/// profile would otherwise render the same tab twice.
fn dedup(providers: Vec<ProviderType>) -> Vec<ProviderType> {
    let mut seen = HashSet::new();
    providers
        .into_iter()
        .filter(|p| seen.insert(p.clone()))
        .collect()
}

/// `input` without its `:name` prefix: `Some("")` for exactly `:name`, the
/// text after the single separating space for `:name query`, else `None`.
fn strip_named_prefix<'a>(input: &'a str, name: &str) -> Option<&'a str> {
    let rest = input.strip_prefix(':')?.strip_prefix(name)?;
    if rest.is_empty() {
        Some(rest)
    } else {
        rest.strip_prefix(' ')
    }
}

impl ProviderFilter {
    /// Create filter from CLI args and config.
    ///
    /// `tabs` is `general.tabs` from config and drives which provider tabs are
    /// shown in the UI when no explicit CLI mode is active. It has no effect on
    /// query routing: when no CLI mode is set, `accept_all=true` causes
    /// `is_active()` to return `true` for every provider regardless.
    pub fn new(
        cli_mode: Option<ProviderType>,
        cli_providers: Option<Vec<ProviderType>>,
        config_providers: &ProvidersConfig,
        tabs: &[String],
    ) -> Self {
        let accept_all = cli_mode.is_none() && cli_providers.is_none();

        let order = if let Some(mode) = cli_mode {
            // --mode overrides everything: single provider
            vec![mode]
        } else if let Some(providers) = cli_providers {
            // --providers overrides config, in the order given
            dedup(providers)
        } else {
            // No CLI restriction: accept_all=true, so is_active() returns true for
            // everything. Build the ordered set only for UI tab display, driven
            // by general.tabs. Falls back to Application + Command if empty.
            let mut set = dedup(
                tabs.iter()
                    .map(|s| ProviderType::from_mode_name(s))
                    .collect(),
            );
            if set.is_empty() {
                if config_providers.applications {
                    set.push(ProviderType::Application);
                }
                if config_providers.commands {
                    set.push(ProviderType::Command);
                }
                if set.is_empty() {
                    set.push(ProviderType::Application);
                }
            }
            set
        };

        let filter = Self {
            enabled: order.iter().cloned().collect(),
            order,
            active_prefix: None,
            accept_all,
            show_all_tab: true,
        };

        #[cfg(feature = "dev-logging")]
        debug!(
            "[Filter] Created with enabled providers: {:?}",
            filter.enabled
        );

        filter
    }

    /// Default filter: apps only
    #[allow(dead_code)]
    pub fn apps_only() -> Self {
        Self {
            order: vec![ProviderType::Application],
            enabled: HashSet::from([ProviderType::Application]),
            active_prefix: None,
            accept_all: false,
            show_all_tab: true,
        }
    }

    /// Toggle a provider on/off. Clears accept_all so the enabled set is
    /// actually used for routing — use restore_all_mode() to go back to All.
    pub fn toggle(&mut self, provider: ProviderType) {
        if self.enabled.contains(&provider) {
            self.enabled.remove(&provider);
            // Ensure at least one provider is always enabled
            if self.enabled.is_empty() {
                self.enable(ProviderType::Application);
            }
            #[cfg(feature = "dev-logging")]
            debug!(
                "[Filter] Toggled OFF {:?}, enabled: {:?}",
                provider, self.enabled
            );
        } else {
            #[cfg(feature = "dev-logging")]
            let provider_debug = format!("{:?}", provider);
            self.enable(provider);
            #[cfg(feature = "dev-logging")]
            debug!(
                "[Filter] Toggled ON {}, enabled: {:?}",
                provider_debug, self.enabled
            );
        }
        self.accept_all = false;
    }

    /// Enable a specific provider. A provider already known keeps its place in
    /// `order`, so toggling a tab off and back on can't move it.
    pub fn enable(&mut self, provider: ProviderType) {
        if !self.order.contains(&provider) {
            self.order.push(provider.clone());
        }
        self.enabled.insert(provider);
    }

    /// Disable a specific provider (ensures at least one remains)
    pub fn disable(&mut self, provider: ProviderType) {
        self.enabled.remove(&provider);
        if self.enabled.is_empty() {
            self.enable(ProviderType::Application);
        }
    }

    /// Set to single provider mode
    pub fn set_single_mode(&mut self, provider: ProviderType) {
        self.enabled.clear();
        self.enable(provider);
        self.accept_all = false;
    }

    /// Restore accept-all mode (used when cycling back to the "All" tab).
    pub fn restore_all_mode(&mut self) {
        self.accept_all = true;
    }

    /// Set prefix mode (from :app, :cmd, etc.)
    pub fn set_prefix(&mut self, prefix: Option<ProviderType>) {
        #[cfg(feature = "dev-logging")]
        if self.active_prefix != prefix {
            debug!(
                "[Filter] Prefix changed: {:?} -> {:?}",
                self.active_prefix, prefix
            );
        }
        self.active_prefix = prefix;
    }

    /// Check if a provider should be searched
    pub fn is_active(&self, provider: ProviderType) -> bool {
        if let Some(ref prefix) = self.active_prefix {
            &provider == prefix
        } else if self.accept_all {
            true
        } else {
            self.enabled.contains(&provider)
        }
    }

    /// Check if provider is in enabled set (ignoring prefix)
    pub fn is_enabled(&self, provider: ProviderType) -> bool {
        self.accept_all || self.enabled.contains(&provider)
    }

    /// The full tab bar for this launch, in configured order, regardless of
    /// which tabs are currently on. `enabled_providers()` is the subset that
    /// is active right now — the tab bar itself must not shrink when a picker
    /// opens on a single tab.
    pub fn tab_order(&self) -> Vec<ProviderType> {
        self.order.clone()
    }

    /// Whether Tab-cycling should pass through the mixed "All" view.
    pub fn show_all_tab(&self) -> bool {
        self.show_all_tab
    }

    /// Drop the "All" view from the tab cycle. Used by picker-style profiles;
    /// callers pair this with `set_single_mode` on the first tab so the launch
    /// opens on a real provider instead of the mixed view.
    pub fn hide_all_tab(&mut self) {
        self.show_all_tab = false;
    }

    /// Whether this filter accepts all provider types
    pub fn is_accept_all(&self) -> bool {
        self.accept_all
    }

    /// Get current active prefix if any
    #[allow(dead_code)]
    pub fn active_prefix(&self) -> Option<ProviderType> {
        self.active_prefix.clone()
    }

    /// Parse query for prefix syntax
    /// Prefixes map to Plugin(type_id) for plugin providers
    pub fn parse_query(query: &str) -> ParsedQuery {
        let trimmed = query.trim_start();

        // Check for tag filter pattern: ":tag:XXX query" or ":tag:XXX"
        if let Some(rest) = trimmed.strip_prefix(":tag:") {
            // Find the end of the tag (space or end of string)
            if let Some(space_idx) = rest.find(' ') {
                let tag = rest[..space_idx].to_lowercase();
                let query_part = rest[space_idx + 1..].to_string();
                #[cfg(feature = "dev-logging")]
                debug!(
                    "[Filter] parse_query({:?}) -> tag={:?}, query={:?}",
                    query, tag, query_part
                );
                return ParsedQuery {
                    prefix: None,
                    tag_filter: Some(tag),
                    query: query_part,
                };
            } else {
                // Just the tag, no query yet
                let tag = rest.to_lowercase();
                return ParsedQuery {
                    prefix: None,
                    tag_filter: Some(tag),
                    query: String::new(),
                };
            }
        }

        // `/` is a shorthand alias for the `:file` prefix. `/foo` and `/ foo`
        // both route to file search with term "foo"; a bare `/` is a partial
        // prefix with an empty query. This produces an identical ParsedQuery to
        // `:file foo`, so the daemon path is shared.
        if let Some(rest) = trimmed.strip_prefix('/') {
            return ParsedQuery {
                prefix: Some(ProviderType::Plugin("filesearch".to_string())),
                tag_filter: None,
                query: rest.trim_start().to_string(),
            };
        }

        // Core prefixes — each entry is tried as ":name " (full) and ":name" (partial)
        let core_prefixes: &[(&str, ProviderType)] = &[
            ("app", ProviderType::Application),
            ("apps", ProviderType::Application),
            ("cmd", ProviderType::Command),
            ("command", ProviderType::Command),
        ];

        // Core prefixes first, then the plugin aliases; each name matches as
        // both full (":name query") and partial (":name").
        let matched = core_prefixes
            .iter()
            .find_map(|(name, provider)| {
                strip_named_prefix(trimmed, name).map(|rest| (provider.clone(), rest))
            })
            .or_else(|| {
                crate::providers::PLUGIN_ALIASES
                    .iter()
                    .find_map(|(name, type_id)| {
                        strip_named_prefix(trimmed, name)
                            .map(|rest| (ProviderType::Plugin(type_id.to_string()), rest))
                    })
            });
        if let Some((provider, rest)) = matched {
            // No name contains a space, so only the full form has one.
            #[cfg(feature = "dev-logging")]
            if trimmed.contains(' ') {
                debug!(
                    "[Filter] parse_query({:?}) -> prefix={:?}, query={:?}",
                    query, provider, rest
                );
            } else {
                debug!(
                    "[Filter] parse_query({:?}) -> partial prefix {:?}",
                    query, provider
                );
            }
            return ParsedQuery {
                prefix: Some(provider),
                tag_filter: None,
                query: rest.to_string(),
            };
        }

        // Dynamic plugin prefix fallback: ":word " or ":word" where word is unknown
        // Maps to Plugin(word) so user plugins with custom prefixes work
        if let Some(rest) = trimmed.strip_prefix(':') {
            if let Some(space_idx) = rest.find(' ') {
                let prefix_word = &rest[..space_idx];
                if !prefix_word.is_empty()
                    && prefix_word
                        .chars()
                        .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
                {
                    return ParsedQuery {
                        prefix: Some(ProviderType::Plugin(prefix_word.to_string())),
                        tag_filter: None,
                        query: rest[space_idx + 1..].to_string(),
                    };
                }
            } else if !rest.is_empty()
                && rest
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
            {
                // Partial prefix (no space yet)
                return ParsedQuery {
                    prefix: Some(ProviderType::Plugin(rest.to_string())),
                    tag_filter: None,
                    query: String::new(),
                };
            }
        }

        let result = ParsedQuery {
            prefix: None,
            tag_filter: None,
            query: query.to_string(),
        };

        #[cfg(feature = "dev-logging")]
        debug!(
            "[Filter] parse_query({:?}) -> prefix={:?}, tag={:?}, query={:?}",
            query, result.prefix, result.tag_filter, result.query
        );

        result
    }

    /// Get enabled providers for UI display, in configured order.
    ///
    /// The order is whatever the user wrote in `general.tabs`, a profile list,
    /// or `--providers` — core and plugin providers alike. Nothing re-sorts it:
    /// the previous core-first sort collapsed every plugin onto one sort key,
    /// so their relative order came out of hash iteration and changed per run.
    pub fn enabled_providers(&self) -> Vec<ProviderType> {
        self.order
            .iter()
            .filter(|p| self.enabled.contains(p))
            .cloned()
            .collect()
    }

    /// Create a filter from a list of mode name strings.
    ///
    /// Maps each string to a ProviderType: "app" -> Application, "cmd" -> Command,
    /// "dmenu" -> Dmenu, anything else -> Plugin(id). An empty list produces an
    /// all-providers filter.
    pub fn from_mode_strings(modes: &[String]) -> Self {
        if modes.is_empty() {
            return Self::all();
        }
        let order = dedup(
            modes
                .iter()
                .map(|s| Self::mode_string_to_provider_type(s))
                .collect(),
        );
        Self {
            enabled: order.iter().cloned().collect(),
            order,
            active_prefix: None,
            accept_all: false,
            show_all_tab: true,
        }
    }

    /// The filter a UI launch starts with, from `--mode`, `--profile` and the
    /// config's tabs. Shared by every frontend.
    pub fn for_launch(args: &CliArgs, config: &Config) -> ProviderFilter {
        // Create filter from CLI args, profile, and config
        let resolved_modes = resolve_modes(args, config);
        let show_all_tab = resolved_modes.as_ref().map(|(_, s)| *s).unwrap_or(true);
        let filter = if let Some((modes, _)) = resolved_modes {
            // CLI --mode or --profile specified explicit modes
            let provider_types: Vec<ProviderType> = modes
                .iter()
                .map(|s| ProviderType::from_mode_name(s))
                .collect();
            let tabs = &config.general.tabs.clone();
            if provider_types.len() == 1 {
                ProviderFilter::new(
                    Some(provider_types[0].clone()),
                    None,
                    &config.providers,
                    tabs,
                )
            } else {
                ProviderFilter::new(None, Some(provider_types), &config.providers, tabs)
            }
        } else {
            let tabs = config.general.tabs.clone();
            ProviderFilter::new(None, None, &config.providers, &tabs)
        };

        // A picker profile opens on its first tab rather than the mixed view
        // it was configured to drop.
        let mut filter = filter;
        if !show_all_tab {
            filter.hide_all_tab();
            if let Some(first) = filter.enabled_providers().first().cloned() {
                filter.set_single_mode(first);
            }
        }
        filter
    }

    /// Moves the view one tab along `tab_order`, forward or back: All, then
    /// each tab, then All again (straight around when the All view is
    /// hidden). Shared by every frontend's Tab key.
    pub fn cycle(&mut self, tab_order: &[ProviderType], forward: bool) {
        if tab_order.is_empty() {
            return;
        }

        let current = self.enabled_providers();
        let show_all = self.show_all_tab();
        // With the All view hidden the cycle is the tabs alone, so a launch
        // that is somehow showing several at once still has to collapse to a
        // single tab rather than being read as "currently All".
        let all_enabled = show_all && current.len() == tab_order.len();

        // Cycle: All -> Provider1 -> Provider2 -> ... -> ProviderN -> All
        // In "All" mode (all providers enabled), we go to first provider (forward) or last (backward)
        // In single-provider mode, we go to next provider or back to All at the boundary
        if all_enabled {
            // Currently showing all, go to first (forward) or last (backward) single provider
            let next = if forward {
                tab_order[0].clone()
            } else {
                tab_order[tab_order.len() - 1].clone()
            };
            self.set_single_mode(next);
        } else if current.len() == 1 {
            let idx = tab_order.iter().position(|p| p == &current[0]).unwrap_or(0);
            let at_boundary = if forward {
                idx == tab_order.len() - 1
            } else {
                idx == 0
            };

            if at_boundary && !show_all {
                // No All view to fall back to: wrap straight around.
                let next = if forward {
                    tab_order[0].clone()
                } else {
                    tab_order[tab_order.len() - 1].clone()
                };
                self.set_single_mode(next);
            } else if at_boundary {
                // At boundary, go back to "All" mode
                for provider in tab_order {
                    self.enable(provider.clone());
                }
                self.restore_all_mode();
            } else {
                // Move to next/previous provider
                let next = if forward {
                    tab_order[idx + 1].clone()
                } else {
                    tab_order[idx - 1].clone()
                };
                self.set_single_mode(next);
            }
        } else {
            // Some but not all providers enabled - go to first provider
            let next = tab_order[0].clone();
            self.set_single_mode(next);
        }
    }

    /// Create a filter that accepts all providers, including any
    /// dynamically loaded plugin.
    ///
    /// Sets `accept_all` so that `is_active`/`is_enabled` return true for
    /// every `ProviderType` without maintaining a static list of plugin IDs.
    /// Core types are still placed in `enabled` for UI purposes (tab display).
    ///
    /// The daemon uses this as the default when no modes are specified.
    pub fn all() -> Self {
        let order = vec![
            ProviderType::Application,
            ProviderType::Command,
            ProviderType::Dmenu,
        ];
        Self {
            enabled: order.iter().cloned().collect(),
            order,
            active_prefix: None,
            accept_all: true,
            show_all_tab: true,
        }
    }

    /// Map a mode string to a ProviderType.
    ///
    /// Delegates to the existing `FromStr` impl on `ProviderType` which maps
    /// "app"/"apps"/"application" -> Application, "cmd"/"command" -> Command,
    /// "dmenu" -> Dmenu, and everything else -> Plugin(id).
    pub fn mode_string_to_provider_type(mode: &str) -> ProviderType {
        let Ok(provider) = mode.parse();
        provider
    }

    /// Display name for the current mode: the active prefix, else the only
    /// enabled provider, else "All". `None` for a plugin, which only its
    /// metadata can name (see `ui::labels::mode_name`).
    pub fn mode_display_name(&self) -> Option<&'static str> {
        let enabled = self.enabled_providers();
        let shown = match (&self.active_prefix, enabled.as_slice()) {
            (Some(prefix), _) => Some(prefix),
            (None, [only]) => Some(only),
            (None, _) => None,
        };
        match shown {
            None => Some("All"),
            Some(ProviderType::Application) => Some("Apps"),
            Some(ProviderType::Command) => Some("Commands"),
            Some(ProviderType::Dmenu) => Some("dmenu"),
            Some(ProviderType::Plugin(_)) => None,
        }
    }
}

/// Resolve which modes to enable based on CLI args and config profiles,
/// along with whether the launch keeps the mixed "All" view in its tab cycle.
///
/// Priority: `--mode` > `--profile` > default (all providers from config).
/// Returns `None` when no explicit mode selection was made. Only a profile can
/// drop the All view; `--mode` is single-provider anyway and a bare
/// `--providers` keeps the default behaviour.
fn resolve_modes(args: &CliArgs, config: &Config) -> Option<(Vec<String>, bool)> {
    // `-m auto` is the default mixed view spelled out, not a provider.
    if let Some(ref mode) = args.mode
        && *mode != ProviderType::Plugin("auto".to_string())
    {
        return Some((vec![mode.to_string()], true));
    }
    if let Some(ref profile_name) = args.profile {
        if let Some(profile) = config.profiles.get(profile_name) {
            return Some((profile.modes.clone(), profile.show_all_tab));
        }
        eprintln!("Unknown profile: {}", profile_name);
        std::process::exit(1);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_display_name_follows_prefix_then_sole_provider() {
        let mut f = ProviderFilter::from_mode_strings(&["app".into(), "cmd".into()]);
        assert_eq!(f.mode_display_name(), Some("All"));
        f.set_prefix(Some(ProviderType::Command));
        assert_eq!(f.mode_display_name(), Some("Commands"));
        f.set_prefix(Some(ProviderType::Plugin("calc".into())));
        assert_eq!(f.mode_display_name(), None, "a plugin is named elsewhere");

        let f = ProviderFilter::from_mode_strings(&["dmenu".into()]);
        assert_eq!(f.mode_display_name(), Some("dmenu"));
        let f = ProviderFilter::from_mode_strings(&["ssh".into()]);
        assert_eq!(f.mode_display_name(), None);
    }

    #[test]
    fn cycle_walks_all_then_each_tab_then_all() {
        let tabs = vec![ProviderType::Application, ProviderType::Command];
        let mut f = ProviderFilter::from_mode_strings(&["app".into(), "cmd".into()]);
        let on = |f: &ProviderFilter| tabs.iter().filter(|p| f.is_enabled((*p).clone())).count();
        assert_eq!(on(&f), 2, "starts on All");
        f.cycle(&tabs, true);
        assert_eq!(f.enabled_providers(), vec![ProviderType::Application]);
        f.cycle(&tabs, true);
        assert_eq!(f.enabled_providers(), vec![ProviderType::Command]);
        f.cycle(&tabs, true);
        assert!(f.is_accept_all() && on(&f) == 2, "back to All");
        f.cycle(&tabs, false);
        assert_eq!(
            f.enabled_providers(),
            vec![ProviderType::Command],
            "backwards from All"
        );

        f.hide_all_tab();
        f.cycle(&tabs, true);
        assert_eq!(
            f.enabled_providers(),
            vec![ProviderType::Application],
            "without All, straight around"
        );
    }

    #[test]
    fn test_parse_query_with_prefix() {
        let result = ProviderFilter::parse_query(":app firefox");
        assert_eq!(result.prefix, Some(ProviderType::Application));
        assert_eq!(result.query, "firefox");
    }

    #[test]
    fn test_parse_query_without_prefix() {
        let result = ProviderFilter::parse_query("firefox");
        assert_eq!(result.prefix, None);
        assert_eq!(result.query, "firefox");
    }

    #[test]
    fn test_parse_query_partial_prefix() {
        let result = ProviderFilter::parse_query(":cmd");
        assert_eq!(result.prefix, Some(ProviderType::Command));
        assert_eq!(result.query, "");
    }

    #[test]
    fn test_parse_query_plugin_prefix() {
        let result = ProviderFilter::parse_query(":calc 5+3");
        assert_eq!(
            result.prefix,
            Some(ProviderType::Plugin("calc".to_string()))
        );
        assert_eq!(result.query, "5+3");
    }

    #[test]
    fn parse_query_matches_every_core_and_plugin_prefix() {
        let core = [
            ("app", ProviderType::Application),
            ("apps", ProviderType::Application),
            ("cmd", ProviderType::Command),
            ("command", ProviderType::Command),
        ];
        let plugins = crate::providers::PLUGIN_ALIASES
            .iter()
            .map(|(name, type_id)| (*name, ProviderType::Plugin(type_id.to_string())));
        let parse = |input: &str| {
            let parsed = ProviderFilter::parse_query(input);
            assert_eq!(parsed.tag_filter, None, "{input:?}");
            (parsed.prefix, parsed.query)
        };

        for (name, provider) in core.into_iter().chain(plugins) {
            assert_eq!(
                parse(&format!(":{name}")),
                (Some(provider.clone()), String::new()),
                "partial :{name}"
            );
            assert_eq!(
                parse(&format!(":{name} some query")),
                (Some(provider), "some query".to_string()),
                "full :{name}"
            );
        }

        let plugin = |id: &str| Some(ProviderType::Plugin(id.to_string()));
        let edges = [
            (":app  x", Some(ProviderType::Application), " x"),
            (":app ", Some(ProviderType::Application), ""),
            ("  :cmd ls", Some(ProviderType::Command), "ls"),
            (":appx", plugin("appx"), ""),
            (":APP", plugin("APP"), ""),
            (":cmds", plugin("cmds"), ""),
            (":sys reboot", plugin("power"), "reboot"),
        ];
        for (input, prefix, query) in edges {
            assert_eq!(parse(input), (prefix, query.to_string()), "{input:?}");
        }
    }

    #[test]
    fn slash_alias_routes_to_filesearch_like_file_prefix() {
        // `/foo` must produce the same ParsedQuery as `:file foo` so file
        // search is reachable without typing the full prefix.
        let slash = ProviderFilter::parse_query("/foo");
        let file = ProviderFilter::parse_query(":file foo");
        assert_eq!(slash.prefix, file.prefix);
        assert_eq!(slash.query, file.query);
        assert_eq!(
            slash.prefix,
            Some(ProviderType::Plugin("filesearch".to_string()))
        );
        assert_eq!(slash.query, "foo");

        // `/ foo` (space after slash) trims to the same term.
        let spaced = ProviderFilter::parse_query("/ foo");
        assert_eq!(spaced.query, "foo");

        // Bare `/` is a partial prefix with an empty query.
        let bare = ProviderFilter::parse_query("/");
        assert_eq!(
            bare.prefix,
            Some(ProviderType::Plugin("filesearch".to_string()))
        );
        assert_eq!(bare.query, "");
    }

    #[test]
    fn parse_query_routes_unknown_prefix_to_plugin_type_id() {
        // Locks in the dynamic-prefix-fallback path (filter.rs:319-347): a
        // prefix not in the hardcoded core/plugin tables — e.g. a user
        // provider's `:smoke` — must still produce Plugin("smoke"). This is
        // what makes user-defined providers reachable by prefix.
        let result = ProviderFilter::parse_query(":smoke item");
        assert_eq!(
            result.prefix,
            Some(ProviderType::Plugin("smoke".to_string()))
        );
        assert_eq!(result.query, "item");

        let bare = ProviderFilter::parse_query(":smoke");
        assert_eq!(bare.prefix, Some(ProviderType::Plugin("smoke".to_string())));
        assert_eq!(bare.query, "");
    }

    #[test]
    fn build_prefix_param_round_trips_through_provider_type() {
        // The wire format is ProviderType's Display impl; the daemon parses
        // it back via FromStr. Verify both ends agree for a user provider.
        use std::str::FromStr;
        let plugin_smoke = ProviderType::Plugin("smoke".to_string());
        let wire = plugin_smoke.to_string();
        assert_eq!(wire, "smoke");
        let parsed = ProviderType::from_str(&wire).unwrap();
        assert_eq!(parsed, plugin_smoke);
    }

    #[test]
    fn tab_order_follows_the_configured_list() {
        // Plugins used to collapse onto one sort key inside a HashSet, so their
        // relative order was hash iteration order and varied per process.
        let tabs: Vec<String> = ["clipboard", "emoji", "app", "rofimoji", "cmd"]
            .iter()
            .map(|s| s.to_string())
            .collect();

        for _ in 0..8 {
            let filter = ProviderFilter::new(None, None, &ProvidersConfig::default(), &tabs);
            let order: Vec<String> = filter
                .enabled_providers()
                .iter()
                .map(|p| p.to_string())
                .collect();
            assert_eq!(order, tabs, "tab order must match the configured list");
        }
    }

    #[test]
    fn tab_order_survives_a_toggle_round_trip() {
        let tabs: Vec<String> = ["clipboard", "emoji", "app"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut filter = ProviderFilter::new(None, None, &ProvidersConfig::default(), &tabs);
        let before = filter.enabled_providers();

        let emoji = ProviderType::Plugin("emoji".to_string());
        filter.toggle(emoji.clone()); // off
        filter.toggle(emoji); // back on

        assert_eq!(
            filter.enabled_providers(),
            before,
            "toggling a tab off and on must not move it"
        );
    }

    #[test]
    fn hiding_the_all_tab_keeps_the_full_tab_bar() {
        // A picker opens on one tab, but the bar still shows every tab it was
        // configured with — tab_order, not the enabled subset, drives the UI.
        let providers = vec![
            ProviderType::Plugin("clipboard".to_string()),
            ProviderType::Plugin("emoji".to_string()),
            ProviderType::Plugin("rofimoji".to_string()),
        ];
        let mut filter = ProviderFilter::new(
            None,
            Some(providers.clone()),
            &ProvidersConfig::default(),
            &[],
        );
        filter.hide_all_tab();
        filter.set_single_mode(providers[0].clone());

        assert!(!filter.show_all_tab());
        assert_eq!(filter.tab_order(), providers);
        assert_eq!(filter.enabled_providers(), vec![providers[0].clone()]);
    }

    #[test]
    fn duplicate_tabs_render_once() {
        let tabs: Vec<String> = ["emoji", "app", "emoji"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let filter = ProviderFilter::new(None, None, &ProvidersConfig::default(), &tabs);
        assert_eq!(filter.enabled_providers().len(), 2);
    }

    #[test]
    fn test_toggle_ensures_one_enabled() {
        let mut filter = ProviderFilter::apps_only();
        filter.toggle(ProviderType::Application);
        // Should still have apps enabled as fallback
        assert!(filter.is_enabled(ProviderType::Application));
    }

    #[test]
    fn test_from_mode_strings_single_core() {
        let filter = ProviderFilter::from_mode_strings(&["app".to_string()]);
        assert!(filter.is_enabled(ProviderType::Application));
        assert!(!filter.is_enabled(ProviderType::Command));
    }

    #[test]
    fn test_from_mode_strings_multiple() {
        let filter = ProviderFilter::from_mode_strings(&[
            "app".to_string(),
            "cmd".to_string(),
            "calc".to_string(),
        ]);
        assert!(filter.is_enabled(ProviderType::Application));
        assert!(filter.is_enabled(ProviderType::Command));
        assert!(filter.is_enabled(ProviderType::Plugin("calc".to_string())));
        assert!(!filter.is_enabled(ProviderType::Dmenu));
    }

    #[test]
    fn test_from_mode_strings_empty_returns_all() {
        let filter = ProviderFilter::from_mode_strings(&[]);
        assert!(filter.is_enabled(ProviderType::Application));
        assert!(filter.is_enabled(ProviderType::Command));
        assert!(filter.is_enabled(ProviderType::Dmenu));
    }

    #[test]
    fn test_from_mode_strings_plugin() {
        let filter = ProviderFilter::from_mode_strings(&["emoji".to_string()]);
        assert!(filter.is_enabled(ProviderType::Plugin("emoji".to_string())));
        assert!(!filter.is_enabled(ProviderType::Application));
    }

    #[test]
    fn test_from_mode_strings_dmenu() {
        let filter = ProviderFilter::from_mode_strings(&["dmenu".to_string()]);
        assert!(filter.is_enabled(ProviderType::Dmenu));
        assert!(!filter.is_enabled(ProviderType::Application));
    }

    #[test]
    fn test_all_includes_core_types() {
        let filter = ProviderFilter::all();
        assert!(filter.is_enabled(ProviderType::Application));
        assert!(filter.is_enabled(ProviderType::Command));
        assert!(filter.is_enabled(ProviderType::Dmenu));
    }

    #[test]
    fn test_all_accepts_any_plugin() {
        let filter = ProviderFilter::all();
        // Known plugins
        assert!(filter.is_enabled(ProviderType::Plugin("calc".to_string())));
        assert!(filter.is_enabled(ProviderType::Plugin("clipboard".to_string())));
        // Arbitrary unknown plugins must also be accepted
        assert!(filter.is_enabled(ProviderType::Plugin("some-future-plugin".to_string())));
        assert!(filter.is_enabled(ProviderType::Plugin("custom-user-plugin".to_string())));
    }

    #[test]
    fn test_all_is_active_for_any_plugin() {
        let filter = ProviderFilter::all();
        assert!(filter.is_active(ProviderType::Application));
        assert!(filter.is_active(ProviderType::Plugin("unknown-plugin".to_string())));
    }

    #[test]
    fn test_all_with_prefix_narrows_scope() {
        let mut filter = ProviderFilter::all();
        filter.set_prefix(Some(ProviderType::Application));
        // Prefix narrows: only Application passes
        assert!(filter.is_active(ProviderType::Application));
        assert!(!filter.is_active(ProviderType::Command));
        assert!(!filter.is_active(ProviderType::Plugin("calc".to_string())));
    }

    #[test]
    fn test_explicit_mode_filter_rejects_unknown_plugins() {
        let filter = ProviderFilter::from_mode_strings(&["app".to_string(), "cmd".to_string()]);
        assert!(filter.is_active(ProviderType::Application));
        assert!(filter.is_active(ProviderType::Command));
        // Plugins not in the explicit list must be rejected
        assert!(!filter.is_active(ProviderType::Plugin("calc".to_string())));
        assert!(!filter.is_active(ProviderType::Plugin("unknown".to_string())));
    }

    #[test]
    fn mode_auto_launches_the_default_mixed_view() {
        use clap::Parser;
        let config = Config::default();
        let auto = CliArgs::try_parse_from(["owlry", "-m", "auto"]).unwrap();
        let plain = CliArgs::try_parse_from(["owlry"]).unwrap();
        let filter = ProviderFilter::for_launch(&auto, &config);
        assert!(filter.is_accept_all());
        assert_eq!(
            filter.enabled_providers(),
            ProviderFilter::for_launch(&plain, &config).enabled_providers()
        );
    }

    #[test]
    fn test_mode_string_to_provider_type_core() {
        assert_eq!(
            ProviderFilter::mode_string_to_provider_type("app"),
            ProviderType::Application
        );
        assert_eq!(
            ProviderFilter::mode_string_to_provider_type("cmd"),
            ProviderType::Command
        );
        assert_eq!(
            ProviderFilter::mode_string_to_provider_type("dmenu"),
            ProviderType::Dmenu
        );
    }

    #[test]
    fn test_mode_string_to_provider_type_plugin() {
        assert_eq!(
            ProviderFilter::mode_string_to_provider_type("calc"),
            ProviderType::Plugin("calc".to_string())
        );
        assert_eq!(
            ProviderFilter::mode_string_to_provider_type("websearch"),
            ProviderType::Plugin("websearch".to_string())
        );
    }

    #[test]
    fn test_mode_string_to_provider_type_aliases() {
        assert_eq!(
            ProviderFilter::mode_string_to_provider_type("apps"),
            ProviderType::Application
        );
        assert_eq!(
            ProviderFilter::mode_string_to_provider_type("application"),
            ProviderType::Application
        );
        assert_eq!(
            ProviderFilter::mode_string_to_provider_type("command"),
            ProviderType::Command
        );
    }
}
