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
use crate::launch::{self, DirectCommand, HandlerResolution, OpenWithContext};
use crate::providers::{LaunchItem, ProviderType};
use crate::ui::{actions, labels, submenu};

use super::palette::Palette;
use owlkit::clipboard::Request;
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
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Look {
    header: HeaderLook,
    field: FieldLook,
    list: ListLook,
    hints: String,
}

/// The mode's name and which tabs are on.
#[derive(Debug, Clone, Default, PartialEq)]
struct HeaderLook {
    mode: String,
    tabs_on: Vec<bool>,
}

/// The field's text, caret, selection and placeholder.
#[derive(Debug, Clone, Default, PartialEq)]
struct FieldLook {
    text: String,
    caret: usize,
    selection: std::ops::Range<usize>,
    placeholder: String,
}

/// Which results ([`Model::show`] counts them), which row is selected,
/// the first row in view and the row under the pointer.
#[derive(Debug, Clone, Default, PartialEq)]
struct ListLook {
    generation: u64,
    selected: usize,
    top: usize,
    hovered: Option<usize>,
}

impl Look {
    /// The parts of the frame that differ between `self` and `other`.
    pub fn changed(&self, other: &Look) -> impl Iterator<Item = Part> {
        [
            (self.header != other.header, Part::Header),
            (self.field != other.field, Part::Field),
            (self.hints != other.hints, Part::Hints),
        ]
        .into_iter()
        .filter_map(|(differs, part)| differs.then_some(part))
        .chain(self.list.changed(&other.list))
    }
}

impl ListLook {
    /// The list's parts that differ from `old`: with the same results at
    /// the same place, only the rows the selection or the pointer left or
    /// reached; otherwise the whole list.
    fn changed(&self, old: &ListLook) -> Vec<Part> {
        if self == old {
            return Vec::new();
        }
        if (self.generation, self.top) != (old.generation, old.top) {
            return vec![Part::List];
        }
        let mut rows = Vec::new();
        if self.selected != old.selected {
            let in_view = |i: usize| i.checked_sub(self.top);
            rows.extend(
                [old.selected, self.selected]
                    .into_iter()
                    .filter_map(in_view),
            );
        }
        if self.hovered != old.hovered {
            rows.extend([old.hovered, self.hovered].into_iter().flatten());
        }
        rows.sort_unstable();
        rows.dedup();
        rows.into_iter().map(Part::Row).collect()
    }
}

/// A part of the frame that is repainted on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Header,
    Field,
    List,
    /// One row of the list, counted from the top of the view.
    Row(usize),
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
    /// What the list shows: the last search's results, or the submenu's
    /// rows that match the field.
    pub results: Vec<LaunchItem>,
    /// The query `results` answer, for the rows that answer it directly
    /// (`ui::highlight`); empty for a submenu's rows.
    pub answered: String,
    /// Counts the times `results` was replaced ([`Model::show`]).
    generation: u64,
    /// Counts the searches sent: an answer is shown only for the latest,
    /// not for one the user typed or tabbed past.
    search: u64,
    pub selected: usize,
    /// The first row in view.
    pub top: usize,
    /// The selected row the view last scrolled to: it follows the selection
    /// only when the selection moves, so the wheel can take it out of view.
    revealed: Option<usize>,
    /// The row under the pointer, counted from the top of the view.
    pub hovered: Option<usize>,
    pub submenu: Option<Submenu>,
    pub dmenu: bool,
    /// `--print`: picking a result writes its text to stdout and exits.
    print: bool,
    prompt: Option<String>,
    pub mode: String,
    pub placeholder: String,
    pub hints: String,
}

impl Model {
    pub fn new(args: &CliArgs, config: Config) -> Model {
        let backend = SearchBackend::for_launch(&config);
        let palette = Palette::from_config(&config.appearance);
        Model::with(args, config, backend, palette)
    }

    /// A tile of the themes sheet: `items` found for `query`, drawn in
    /// `palette`, with the default config and no daemon. Its frecency store
    /// loads and writes nothing.
    #[cfg(test)]
    pub(super) fn sample(palette: Palette, query: &str, items: Vec<LaunchItem>) -> Model {
        use crate::data::FrecencyStore;
        use crate::providers::ProviderManager;
        use clap::Parser;
        let backend = SearchBackend::Local {
            providers: Box::new(ProviderManager::new(Vec::new(), Vec::new())),
            frecency: FrecencyStore::at(std::path::PathBuf::new()),
        };
        let args = CliArgs::parse_from(["owlry"]);
        let mut m = Model::with(&args, Config::default(), backend, palette);
        m.edit = TextField::new(query);
        m.show(items, query.to_owned());
        m
    }

    /// A model that searches through `backend` and draws in `palette`.
    fn with(args: &CliArgs, config: Config, mut backend: SearchBackend, palette: Palette) -> Model {
        let filter = ProviderFilter::for_launch(args, &config);
        let descs = backend
            .available_providers()
            .into_iter()
            .map(|d| (d.id.clone(), d))
            .collect();
        let dmenu = backend.is_dmenu_mode();
        let mut m = Model {
            tab_order: filter.tab_order(),
            hints: labels::hints(&config.providers),
            config,
            backend: RefCell::new(backend),
            filter,
            descs,
            palette,
            edit: TextField::new(""),
            results: Vec::new(),
            answered: String::new(),
            generation: 0,
            search: 0,
            selected: 0,
            top: 0,
            revealed: None,
            hovered: None,
            submenu: None,
            dmenu,
            print: args.print,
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
        self.show(items, String::new());
    }

    /// A search is going out: its number, for [`Model::results_for`].
    pub fn next_search(&mut self) -> u64 {
        self.search += 1;
        self.search
    }

    /// The results of search `n`; dropped unless it is the latest search
    /// and no submenu took the list. True if shown.
    pub fn results_for(&mut self, n: u64, query: String, items: Vec<LaunchItem>) -> bool {
        if self.submenu.is_some() || n != self.search {
            return false;
        }
        self.show(items, query);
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
        self.show(items, query);
    }

    /// Puts `items`, the answer to `query`, in the list, the first selected.
    fn show(&mut self, items: Vec<LaunchItem>, query: String) {
        self.results = items;
        self.answered = query;
        self.generation += 1;
        self.selected = 0;
        self.top = 0;
    }

    /// What the frame shows, part by part, to find the parts that changed.
    pub fn look(&self) -> Look {
        Look {
            header: HeaderLook {
                mode: self.mode.clone(),
                tabs_on: self
                    .tab_order
                    .iter()
                    .map(|p| self.filter.is_enabled(p.clone()))
                    .collect(),
            },
            field: FieldLook {
                text: self.edit.text().to_owned(),
                caret: self.edit.caret(),
                selection: self.edit.selection(),
                placeholder: self.placeholder.clone(),
            },
            list: ListLook {
                generation: self.generation,
                selected: self.selected,
                top: self.top,
                hovered: self.hovered,
            },
            hints: self.hints.clone(),
        }
    }

    pub fn selected_item(&self) -> Option<&LaunchItem> {
        self.results.get(self.selected)
    }

    /// What the window does after `cmd`, and what the key asked of the
    /// clipboard (only an editing key asks anything).
    pub fn key(&mut self, cmd: Cmd) -> (After, Request) {
        match cmd {
            Cmd::Edit(press) => self.edit_key(press),
            cmd => (self.command(cmd), Request::default()),
        }
    }

    /// An editing key for the field. Backspace on an empty field backs out.
    fn edit_key(&mut self, press: Press) -> (After, Request) {
        if press.key == Key::Backspace && self.edit.text().is_empty() {
            return (self.back(), Request::default());
        }
        let edited = self.edit.key(&press);
        let after = if edited.changed {
            self.changed()
        } else {
            After::Redraw
        };
        (after, edited.into())
    }

    /// A key that navigates, switches tabs, opens or closes.
    fn command(&mut self, cmd: Cmd) -> After {
        match cmd {
            Cmd::Escape => self.back(),
            Cmd::Edit(press) => self.edit_key(press).0,
            // Up and Down bring the selection into view even when it stays
            // put at the list's end, after the wheel scrolled it away.
            Cmd::Down => {
                if self.selected + 1 < self.results.len() {
                    self.selected += 1;
                }
                self.revealed = None;
                After::Redraw
            }
            Cmd::Up => {
                self.selected = self.selected.saturating_sub(1);
                self.revealed = None;
                After::Redraw
            }
            Cmd::Right => {
                let acts = self
                    .selected_item()
                    .filter(|_| self.submenu.is_none() && !self.print)
                    .map(|item| (format!("{} — Actions", item.name), actions::for_item(item)));
                match acts {
                    Some((title, items)) if !items.is_empty() => {
                        self.enter_actions(title, items);
                        After::Redraw
                    }
                    // No actions: Right moves the field's caret.
                    _ => self.edit_key(Press::from(Key::Right)).0,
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
                .filter(|i| submenu::matches(i, &q))
                .cloned()
                .collect();
            self.show(items, String::new());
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
        After::Close(self.cancel_code())
    }

    /// The exit code of a close without a pick: 1 where a caller reads
    /// stdout (dmenu, `--print`), as dmenu does, else 0.
    pub fn cancel_code(&self) -> i32 {
        if self.dmenu || self.print { 1 } else { 0 }
    }

    /// A submenu of `items` over the results, labelled as the GTK client
    /// labels it.
    fn enter_submenu(
        &mut self,
        title: &str,
        items: Vec<LaunchItem>,
        open_with: Option<OpenWithContext>,
        placeholder: String,
        hints: &str,
    ) {
        let saved_text = self.edit.text().to_owned();
        self.edit.set("");
        self.show(items.clone(), String::new());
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
        let placeholder = labels::actions_placeholder(&title);
        self.enter_submenu(&title, items, None, placeholder, labels::ACTIONS_HINTS);
    }

    /// The "Open with…" picker for `path`: every installed application.
    fn open_with(&mut self, path: &str) -> After {
        if let Some((ctx, apps)) = launch::open_with_choices(path, &self.backend, &self.config) {
            self.enter_submenu(
                labels::OPEN_WITH_TITLE,
                apps,
                Some(ctx),
                labels::OPEN_WITH_PLACEHOLDER.into(),
                labels::OPEN_WITH_HINTS,
            );
        }
        After::Redraw
    }

    /// Enter: a typed command, else the selected row.
    fn enter(&mut self, shift: bool) -> After {
        if let Some(command) = self.typed_command(shift) {
            launch::run_direct(&command, &self.config);
            return After::Close(0);
        }
        self.activate(shift)
    }

    /// A click or a tap on the row `row` rows below the top of the view:
    /// as in the GTK client's list, one click takes it.
    pub fn click(&mut self, row: usize) -> After {
        let i = self.top + row;
        if i >= self.results.len() {
            return After::Same;
        }
        self.selected = i;
        self.activate(false)
    }

    /// The pointer is over the row `row` rows below the top of the view, or
    /// over none.
    pub fn point_at(&mut self, row: Option<usize>) -> After {
        if self.hovered == row {
            return After::Same;
        }
        self.hovered = row;
        After::Redraw
    }

    /// The wheel or a drag moved the view `rows` rows (down is positive),
    /// with `in_view` rows in view. The selection stays where it is.
    pub fn scroll(&mut self, rows: isize, in_view: usize) -> After {
        let last = self.results.len().saturating_sub(in_view.max(1));
        let top = self.top.saturating_add_signed(rows).min(last);
        if top == self.top {
            return After::Same;
        }
        self.top = top;
        After::Redraw
    }

    /// The selected row taken, as the GTK client's activate handler.
    fn activate(&mut self, shift: bool) -> After {
        let close = After::Close(0);
        let Some(item) = self.selected_item().cloned() else {
            return self.enter_on_nothing();
        };
        if self.print {
            return self.print_item(&item);
        }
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
            && let Some(actions) = self
                .backend
                .get_mut()
                .query_submenu_actions(&request.provider_id, &request.data)
        {
            self.enter_actions(item.name, actions);
            return After::Redraw;
        }
        if launch::handle_item_action(&item, &self.config, &self.backend) {
            close
        } else {
            self.changed()
        }
    }

    /// The typed command Enter runs whole instead of a result, so `mpv
    /// VIDEO` runs `mpv VIDEO` and not the bare `mpv` it matches. Not in
    /// dmenu, `--print` or a submenu, and not on Shift+Enter over a file
    /// row, which opens "Open with…" first, as in the GTK client.
    fn typed_command(&self, shift: bool) -> Option<DirectCommand> {
        if self.dmenu || self.print || self.submenu.is_some() || !self.config.providers.commands {
            return None;
        }
        if shift
            && self
                .selected_item()
                .and_then(launch::filesearch_open_path)
                .is_some()
        {
            return None;
        }
        launch::direct_command(self.edit.text())
    }

    /// Enter with no result: dmenu prints the typed text and closes, as
    /// dmenu does; otherwise nothing happens.
    fn enter_on_nothing(&self) -> After {
        let text = self.edit.text();
        if self.dmenu && !text.is_empty() {
            println!("{text}");
            return After::Close(0);
        }
        After::Same
    }

    /// `--print`: writes `item`'s text and closes, or says why it has none
    /// and stays open.
    fn print_item(&self, item: &LaunchItem) -> After {
        match launch::print_selection(item, &self.config, &self.backend) {
            Ok(()) => After::Close(0),
            Err(message) => {
                log::warn!("{message}");
                crate::notify::notify("Nothing to print", &message);
                After::Same
            }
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

    /// Brings the selected row among the `rows` in view when it moved since
    /// the view last followed it (as owlkit's lists do), and keeps the view
    /// from running past the last row.
    pub fn keep_selected_in_view(&mut self, rows: usize) {
        let rows = rows.max(1);
        if self.revealed != Some(self.selected) {
            if self.selected < self.top {
                self.top = self.selected;
            } else if self.selected >= self.top + rows {
                self.top = self.selected + 1 - rows;
            }
            self.revealed = Some(self.selected);
        }
        self.top = self.top.min(self.results.len().saturating_sub(rows));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_names_only_the_parts_that_changed() {
        let a = Look::default();
        assert_eq!(a.changed(&a).count(), 0);
        let mut b = a.clone();
        b.field.caret = 1;
        b.list.selected = 2;
        assert_eq!(
            b.changed(&a).collect::<Vec<_>>(),
            [Part::Field, Part::Row(0), Part::Row(2)]
        );
        // New results, or the view scrolled: the whole list.
        let mut d = b.clone();
        d.list.generation += 1;
        assert_eq!(d.changed(&b).collect::<Vec<_>>(), [Part::List]);
        let mut e = b.clone();
        e.list.top = 1;
        e.list.hovered = Some(4);
        assert_eq!(e.changed(&b).collect::<Vec<_>>(), [Part::List]);
        // The pointer moved over the list: the rows it left and reached;
        // a selection above the view has no row in it.
        let mut f = e.clone();
        f.list.hovered = Some(1);
        f.list.selected = 0;
        assert_eq!(
            f.changed(&e).collect::<Vec<_>>(),
            [Part::Row(1), Part::Row(4)]
        );
        let mut c = a.clone();
        c.header.tabs_on.push(true);
        c.hints.push('x');
        assert_eq!(
            c.changed(&a).collect::<Vec<_>>(),
            [Part::Header, Part::Hints]
        );
    }

    #[test]
    fn print_mode_has_no_actions_and_cancels_with_1() {
        use crate::providers::{ItemActivation, ItemSource, ProviderType};
        let item = LaunchItem {
            id: "htop".into(),
            name: "htop".into(),
            description: None,
            icon: None,
            provider: ProviderType::Command,
            command: "htop".into(),
            terminal: false,
            activation: ItemActivation::Launch,
            tags: Vec::new(),
            source: ItemSource::Core,
        };
        let palette = || Palette::of(&owlkit::Variant::apex(owlkit::Flavor::Neon));
        let mut m = Model::sample(palette(), "", vec![item.clone()]);
        m.key(Cmd::Right);
        assert!(
            m.submenu.is_some(),
            "the item has actions outside print mode"
        );

        let mut m = Model::sample(palette(), "", vec![item]);
        m.print = true;
        m.key(Cmd::Right);
        assert!(m.submenu.is_none());
        assert_eq!(m.key(Cmd::Escape).0, After::Close(1));
    }

    #[test]
    fn the_wheel_scrolls_the_view_and_leaves_the_selection() {
        use crate::providers::{ItemActivation, ItemSource, ProviderType};
        let items = (0..10)
            .map(|i| LaunchItem {
                id: format!("{i}"),
                name: format!("item {i}"),
                description: None,
                icon: None,
                provider: ProviderType::Dmenu,
                command: String::new(),
                terminal: false,
                activation: ItemActivation::Launch,
                tags: Vec::new(),
                source: ItemSource::Core,
            })
            .collect();
        let palette = Palette::of(&owlkit::Variant::apex(owlkit::Flavor::Neon));
        let mut m = Model::sample(palette, "", items);
        m.keep_selected_in_view(4);
        assert_eq!(m.scroll(3, 4), After::Redraw);
        m.keep_selected_in_view(4);
        assert_eq!(
            (m.top, m.selected),
            (3, 0),
            "the selection stays out of view"
        );
        assert_eq!(m.scroll(100, 4), After::Redraw);
        assert_eq!(m.top, 6, "no further than the last row");
        assert_eq!(m.scroll(1, 4), After::Same);
        m.key(Cmd::Down);
        m.keep_selected_in_view(4);
        assert_eq!((m.top, m.selected), (1, 1), "a key brings it back");
        assert_eq!(m.point_at(Some(2)), After::Redraw);
        assert_eq!(m.point_at(Some(2)), After::Same);

        // A click takes the row under it, scrolled: in print mode, by
        // printing it (a dmenu row's text is its name).
        m.print = true;
        assert_eq!(m.click(9), After::Same, "past the last row");
        assert_eq!(m.click(2), After::Close(0));
        assert_eq!(m.selected, 3);

        // Up on the first row and Down on the last move nothing, but still
        // bring a selection the wheel took out of view back into it.
        for _ in 0..3 {
            m.key(Cmd::Up);
        }
        m.keep_selected_in_view(4);
        m.scroll(3, 4);
        m.keep_selected_in_view(4);
        assert_eq!((m.top, m.selected), (3, 0), "scrolled away from row 0");
        m.key(Cmd::Up);
        m.keep_selected_in_view(4);
        assert_eq!((m.top, m.selected), (0, 0), "Up at the top brings it back");

        for _ in 0..9 {
            m.key(Cmd::Down);
        }
        m.keep_selected_in_view(4);
        assert_eq!((m.top, m.selected), (6, 9), "Down reaches the last row");
        m.scroll(-6, 4);
        m.keep_selected_in_view(4);
        assert_eq!(m.top, 0, "scrolled away from the last row");
        m.key(Cmd::Down);
        m.keep_selected_in_view(4);
        assert_eq!(
            (m.top, m.selected),
            (6, 9),
            "Down at the end brings it back"
        );
    }

    #[test]
    fn dmenu_enter_with_no_match_closes_with_the_typed_text() {
        let palette = || Palette::of(&owlkit::Variant::apex(owlkit::Flavor::Neon));
        let mut m = Model::sample(palette(), "zzz", Vec::new());
        m.dmenu = true;
        assert_eq!(m.key(Cmd::Enter { shift: false }).0, After::Close(0));

        let mut m = Model::sample(palette(), "", Vec::new());
        m.dmenu = true;
        assert_eq!(m.key(Cmd::Enter { shift: false }).0, After::Same);
    }

    #[test]
    fn shift_enter_keeps_the_typed_command() {
        use crate::providers::{ItemActivation, ItemSource, ProviderType};
        let palette = || Palette::of(&owlkit::Variant::apex(owlkit::Flavor::Neon));
        let m = Model::sample(palette(), "printf hello", Vec::new());
        assert!(m.typed_command(false).is_some());
        assert!(m.typed_command(true).is_some());

        // Over a file row, Shift+Enter opens "Open with…" instead.
        let file = LaunchItem {
            id: "file:/tmp/notes.txt".into(),
            name: "notes.txt".into(),
            description: None,
            icon: None,
            provider: ProviderType::Plugin("filesearch".into()),
            command: String::new(),
            terminal: false,
            activation: ItemActivation::Launch,
            tags: Vec::new(),
            source: ItemSource::Core,
        };
        let m = Model::sample(palette(), "printf hello", vec![file]);
        assert!(m.typed_command(false).is_some());
        assert!(m.typed_command(true).is_none());
    }
}
