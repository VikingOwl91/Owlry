use super::*;
use crate::launch;
use crate::ui::labels;

impl MainWindow {
    /// Enter the "Open with…" application picker for `file_path`.
    ///
    /// Reuses the submenu UI: the full installed-app list is shown (searchable
    /// by typing) and an `OpenWithContext` is recorded so row selection opens
    /// or associates the file instead of launching the app standalone.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn enter_open_with_picker(
        backend: &Rc<RefCell<SearchBackend>>,
        config: &Config,
        submenu_state: &Rc<RefCell<SubmenuState>>,
        results_list: &ListBox,
        current_results: &Rc<RefCell<Vec<LaunchItem>>>,
        lazy_state: &Rc<RefCell<LazyLoadState>>,
        mode_label: &Label,
        hints_label: &Label,
        search_entry: &Entry,
        file_path: &str,
    ) {
        let Some((ctx, apps)) = launch::open_with_choices(file_path, backend, config) else {
            return;
        };

        {
            let mut state = submenu_state.borrow_mut();
            state.active = true;
            state.items = apps.clone();
            state.saved_search = search_entry.text().to_string();
            state.open_with = Some(ctx);
        }

        mode_label.set_label(&format!("← {}", labels::OPEN_WITH_TITLE));
        hints_label.set_label(labels::OPEN_WITH_HINTS);
        search_entry.set_text("");
        search_entry.set_placeholder_text(Some(labels::OPEN_WITH_PLACEHOLDER));

        Self::show_results(results_list, current_results, lazy_state, apps, "");
    }
}
