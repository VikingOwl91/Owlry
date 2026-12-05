//! What the owlkit client shows and what its keys do, with no Wayland in
//! it: the search text, the results and the selected one, the tabs, and the
//! submenu (a result's actions, a provider's submenu, or the "Open with…"
//! picker). The semantics are the GTK client's (`ui/main_window/`); the
//! framework-free parts are shared through `crate::launch`, `ui::actions`,
//! `ui::labels` and `ProviderFilter`.

use std::cell::RefCell;
use std::collections::HashMap;

use crate::backend::SearchBackend;
use crate::cli::CliArgs;
use crate::config::Config;
use crate::filter::ProviderFilter;
use crate::ipc::ProviderDesc;
use crate::launch::{self, HandlerResolution, OpenWithContext};
use crate::providers::{LaunchItem, ProviderType};
use crate::ui::{actions, labels, submenu};

use super::palette::Palette;
use owlkit::kit::{Key, Press, TextField};

/// A key, as the model reads it.
#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    /// An editing key or typed text, for the search field, with its
    /// modifiers.
    Edit(Press),
    Up,
    Down,
    /// Right: a result's actions, else the field's cursor.
    Right,
    /// Tab (true) or Shift+Tab (false).
    Cycle(bool),
    /// Ctrl+1..9: the tab at this index on or off.
    Toggle(usize),
    /// Enter, with Shift or not.
    Enter {
        shift: bool,
    },
    Escape,
}

/// What the window does after a key or a result.
#[derive(Debug, PartialEq)]
pub enum After {
    /// Nothing changed.
    Same,
    /// Draw again.
    Redraw,
    /// Draw again, and search for the field's text after the debounce.
    Search,
    /// Close the window; the process exits with this code.
    Close(i32),
}

/// A submenu over the results: its rows, the search text it replaced, and
/// the file it opens when it is the "Open with…" picker.
pub struct Submenu {
    pub items: Vec<LaunchItem>,
    saved_text: String,
    open_with: Option<OpenWithContext>,
}

/// What the frame shows, part by part: two are compared to repaint only the
/// parts that differ.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    /// The mode's name and which tabs are on.
    header: (String, Vec<bool>),
    /// The field's text, its caret, its selection and its placeholder.
    field: (String, usize, std::ops::Range<usize>, String),
    /// The results' generation and the selected row.
    list: (u64, usize),
    hints: String,
}

impl Look {
    /// The parts of the frame that differ between `self` and `other`.
    pub fn changed(&self, other: &Look) -> Vec<Part> {
        let mut parts = Vec::new();
        if self.header != other.header {
            parts.push(Part::Header);
        }
        if self.field != other.field {
            parts.push(Part::Field);
        }
        if self.list != other.list {
            parts.push(Part::List);
        }
        if self.hints != other.hints {
            parts.push(Part::Hints);
        }
        parts
    }
}

/// A part of the frame that is repainted on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Header,
    Field,
    List,
    Hints,
}

pub struct Model {
    pub config: Config,
    pub backend: RefCell<SearchBackend>,
    pub filter: ProviderFilter,
    pub descs: HashMap<String, ProviderDesc>,
    pub tab_order: Vec<ProviderType>,
    pub palette: Palette,
    pub edit: TextField,
    /// Set by a key that asks the clipboard; the window takes it.
    pub clip: owlkit::clipboard::Request,
    /// What the list shows: the last search's results, or the submenu's
    /// rows that match the field.
    pub results: Vec<LaunchItem>,
    /// Counts the times `results` was replaced ([`Model::show`]).
    generation: u64,
    /// Counts the searches sent: an answer is shown only for the latest,
    /// not for one the user typed or tabbed past.
    search: u64,
    pub selected: usize,
    /// The first row in view.
    pub top: usize,
    pub submenu: Option<Submenu>,
    pub dmenu: bool,
    prompt: Option<String>,
    pub mode: String,
    pub placeholder: String,
    pub hints: String,
}

impl Model {
    pub fn new(args: &CliArgs, config: Config) -> Model {
        let mut backend = SearchBackend::for_launch(&config);
        let filter = ProviderFilter::for_launch(args, &config);
        let descs = backend
            .available_providers()
            .into_iter()
            .map(|d| (d.id.clone(), d))
            .collect();
        let dmenu = backend.is_dmenu_mode();
        let palette = Palette::from_config(&config.appearance);
        let mut m = Model {
            tab_order: filter.tab_order(),
            hints: labels::hints(&config.providers),
            config,
            backend: RefCell::new(backend),
            filter,
            descs,
            palette,
            edit: TextField::new(""),
            clip: owlkit::clipboard::Request::default(),
            results: Vec::new(),
            generation: 0,
            search: 0,
            selected: 0,
            top: 0,
            submenu: None,
            dmenu,
            prompt: args.prompt.clone(),
            mode: String::new(),
            placeholder: String::new(),
        };
        m.relabel();
        m
    }

    /// The results for an empty field, searched now (the GTK client does the
    /// same right after its window is presented).
    pub fn initial_search(&mut self) {
        let max = self.config.general.max_results;
        let items = self
            .backend
            .get_mut()
            .search("", max, &self.filter, &self.config);
        self.show(items);
    }

    /// A search is going out: its number, for [`Model::results_for`].
    pub fn next_search(&mut self) -> u64 {
        self.search += 1;
        self.search
    }

    /// The results of search `n`; dropped unless it is the latest search
    /// and no submenu took the list. True if shown.
    pub fn results_for(&mut self, n: u64, items: Vec<LaunchItem>) -> bool {
        if self.submenu.is_some() || n != self.search {
            return false;
        }
        self.show(items);
        true
    }

    /// The parsed field: its query and tag, with the filter's prefix set.
    pub fn parsed_query(&mut self) -> (String, Option<String>) {
        let parsed = ProviderFilter::parse_query(self.edit.text());
        self.filter.set_prefix(parsed.prefix.clone());
        (parsed.query, parsed.tag_filter)
    }

    /// Searches the field's text in place: the local backend (dmenu) has no
    /// async path.
    pub fn search_now(&mut self) {
        let (query, tag) = self.parsed_query();
        let max = self.config.general.max_results;
        let items = self.backend.get_mut().search_with_tag(
            &query,
            max,
            &self.filter,
            &self.config,
            tag.as_deref(),
        );
        self.show(items);
    }

    /// Puts `items` in the list, the first selected.
    fn show(&mut self, items: Vec<LaunchItem>) {
        self.results = items;
        self.generation += 1;
        self.selected = 0;
        self.top = 0;
    }

    /// What the frame shows, part by part, to find the parts that changed.
    pub fn look(&self) -> Look {
        Look {
            header: (
                self.mode.clone(),
                self.tab_order
                    .iter()
                    .map(|p| self.filter.is_enabled(p.clone()))
                    .collect(),
            ),
            field: (
                self.edit.text().to_owned(),
                self.edit.caret(),
                self.edit.selection(),
                self.placeholder.clone(),
            ),
            list: (self.generation, self.selected),
            hints: self.hints.clone(),
        }
    }

    pub fn selected_item(&self) -> Option<&LaunchItem> {
        self.results.get(self.selected)
    }

    pub fn key(&mut self, cmd: Cmd) -> After {
        match cmd {
            Cmd::Escape => self.back(),
            Cmd::Edit(Press {
                key: Key::Backspace,
                ..
            }) if self.edit.text().is_empty() => self.back(),
            Cmd::Edit(press) => {
                let edited = self.edit.key(&press);
                let changed = edited.changed;
                self.clip = edited.into();
                if changed {
                    self.changed()
                } else {
                    After::Redraw
                }
            }
            Cmd::Down => {
                if self.selected + 1 < self.results.len() {
                    self.selected += 1;
                }
                After::Redraw
            }
            Cmd::Up => {
                self.selected = self.selected.saturating_sub(1);
                After::Redraw
            }
            Cmd::Right => {
                let acts = self
                    .selected_item()
                    .filter(|_| self.submenu.is_none())
                    .map(|item| (format!("{} — Actions", item.name), actions::for_item(item)));
                match acts {
                    Some((title, items)) if !items.is_empty() => {
                        self.enter_actions(title, items);
                        After::Redraw
                    }
                    _ => self.key(Cmd::Edit(Press::from(Key::Right))),
                }
            }
            Cmd::Cycle(forward) if self.submenu.is_none() => {
                self.filter.cycle(&self.tab_order, forward);
                self.relabel();
                After::Search
            }
            Cmd::Toggle(i) if self.submenu.is_none() => match self.tab_order.get(i) {
                Some(p) => {
                    self.filter.toggle(p.clone());
                    self.relabel();
                    After::Search
                }
                None => After::Same,
            },
            Cmd::Cycle(_) | Cmd::Toggle(_) => After::Same,
            Cmd::Enter { shift } => self.enter(shift),
        }
    }

    /// `text` from the clipboard, over the field's selection.
    pub fn paste(&mut self, text: &str) -> After {
        if self.edit.paste(text) {
            self.changed()
        } else {
            After::Same
        }
    }

    /// The field changed: a submenu filters at once, a search waits for the
    /// debounce.
    fn changed(&mut self) -> After {
        if let Some(sub) = &self.submenu {
            let q = self.edit.text().to_lowercase();
            let items = sub
                .items
                .iter()
                .filter(|i| {
                    q.is_empty()
                        || i.name.to_lowercase().contains(&q)
                        || i.description
                            .as_ref()
                            .is_some_and(|d| d.to_lowercase().contains(&q))
                })
                .cloned()
                .collect();
            self.show(items);
            return After::Redraw;
        }
        self.parsed_query();
        self.relabel();
        After::Search
    }

    /// Escape, or Backspace on an empty field: out of a submenu, else close.
    fn back(&mut self) -> After {
        if let Some(sub) = self.submenu.take() {
            self.edit.set(&sub.saved_text);
            self.relabel();
            return After::Search;
        }
        After::Close(if self.dmenu { 1 } else { 0 })
    }

    /// A submenu of `items` over the results, labelled as the GTK client
    /// labels it.
    fn enter_submenu(
        &mut self,
        title: String,
        items: Vec<LaunchItem>,
        open_with: Option<OpenWithContext>,
        (placeholder, hints): (String, &str),
    ) {
        let saved_text = self.edit.text().to_owned();
        self.edit.set("");
        self.show(items.clone());
        self.mode = format!("← {title}");
        self.placeholder = placeholder;
        self.hints = hints.into();
        self.submenu = Some(Submenu {
            items,
            saved_text,
            open_with,
        });
    }

    /// A result's actions, or a provider's submenu.
    fn enter_actions(&mut self, title: String, items: Vec<LaunchItem>) {
        let placeholder = format!("Filter {title} actions...");
        let hints = "Enter: execute  Esc/Backspace: back  ↑↓: navigate";
        self.enter_submenu(title, items, None, (placeholder, hints));
    }

    /// The "Open with…" picker for `path`: every installed application.
    fn open_with(&mut self, path: &str) -> After {
        let mime = launch::xdg_mime_query(&["query", "filetype", path]).unwrap_or_default();
        let apps = launch::fetch_applications(&self.backend, &self.config);
        if apps.is_empty() {
            crate::notify::notify("Open with", "No applications available to open this file");
            return After::Redraw;
        }
        self.enter_submenu(
            "Open with…".into(),
            apps,
            Some(OpenWithContext {
                path: path.to_owned(),
                mime,
            }),
            (
                "Filter applications...".into(),
                "Enter: open once  Shift+Enter: set as default  Esc: back",
            ),
        );
        After::Redraw
    }

    /// Enter on the selected row (or a typed command), as the GTK client's
    /// activate handler.
    fn enter(&mut self, shift: bool) -> After {
        let close = After::Close(0);
        if !self.dmenu
            && self.submenu.is_none()
            && !shift
            && self.config.providers.commands
            && let Some(command) = launch::direct_command(self.edit.text())
        {
            launch::run_direct(&command, &self.config);
            return close;
        }
        let Some(item) = self.selected_item().cloned() else {
            return After::Same;
        };
        if let Some(ctx) = self.submenu.as_ref().and_then(|s| s.open_with.clone()) {
            launch::pick_application(&item, &ctx, shift, &self.config);
            return close;
        }
        if let Some(path) = launch::filesearch_open_path(&item)
            && (shift
                || matches!(
                    launch::resolve_default_handler(&path),
                    HandlerResolution::NoAssociation
                ))
        {
            return self.open_with(&path);
        }
        if let Some(request) = submenu::request_for_item(&item)
            && let Some((title, actions)) = self.backend.get_mut().query_submenu_actions(
                &request.provider_id,
                &request.data,
                &item.name,
            )
        {
            self.enter_actions(title, actions);
            return After::Redraw;
        }
        if launch::handle_item_action(&item, &self.config, &self.backend) {
            close
        } else {
            self.changed()
        }
    }

    /// The mode name, the placeholder and the hints, after the filter
    /// changed or a submenu closed.
    fn relabel(&mut self) {
        self.mode = labels::mode_name(&self.filter, &self.descs);
        self.placeholder = self
            .prompt
            .clone()
            .unwrap_or_else(|| labels::placeholder(&self.filter, &self.descs));
        self.hints = labels::hints(&self.config.providers);
    }

    /// Keeps the selected row among the `rows` in view.
    pub fn keep_selected_in_view(&mut self, rows: usize) {
        let rows = rows.max(1);
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + rows {
            self.top = self.selected + 1 - rows;
        }
    }
}
