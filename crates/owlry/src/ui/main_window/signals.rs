use super::*;
use crate::launch::{self, HandlerResolution};
use crate::ui::labels;
use crate::ui::submenu;

/// Debounce delay for search input (milliseconds).
const SEARCH_DEBOUNCE_MS: u64 = 50;

impl MainWindow {
    pub(super) fn setup_signals(&self) {
        self.connect_search_changed();
        self.connect_search_activate();
        self.connect_filter_buttons();
        self.setup_keyboard_navigation();
        self.connect_row_activated();
    }

    /// Search input handling with prefix detection and debouncing.
    fn connect_search_changed(&self) {
        let backend = self.backend.clone();
        let results_list = self.results_list.clone();
        let config = self.config.clone();
        let current_results = self.current_results.clone();
        let filter = self.filter.clone();
        let mode_label = self.mode_label.clone();
        let search_entry_for_change = self.search_entry.clone();
        let submenu_state = self.submenu_state.clone();
        let lazy_state = self.lazy_state.clone();
        let debounce_source = self.debounce_source.clone();
        let descs = self.provider_descs.clone();

        self.search_entry.connect_changed(move |entry| {
            let raw_query = entry.text();

            // If in submenu, filter immediately (no debounce needed for small local lists)
            if submenu_state.borrow().active {
                let state = submenu_state.borrow();
                let query = raw_query.to_lowercase();

                let filtered: Vec<LaunchItem> = state
                    .items
                    .iter()
                    .filter(|item| crate::ui::submenu::matches(item, &query))
                    .cloned()
                    .collect();

                // Clear and repopulate
                Self::show_results(&results_list, &current_results, &lazy_state, filtered, "");
                return;
            }

            // Normal mode: update prefix/UI immediately for responsiveness
            let parsed = ProviderFilter::parse_query(&raw_query);

            {
                let mut f = filter.borrow_mut();
                f.set_prefix(parsed.prefix.clone());
            }

            mode_label.set_label(&labels::mode_name(&filter.borrow(), &descs));

            if let Some(ref prefix) = parsed.prefix {
                search_entry_for_change
                    .set_placeholder_text(Some(&labels::prefix_placeholder(prefix, &descs)));
            }

            // Cancel any pending debounced search
            if let Some(source_id) = debounce_source.borrow_mut().take() {
                source_id.remove();
            }

            // Clone references for the debounced closure
            let backend = backend.clone();
            let results_list = results_list.clone();
            let config = config.clone();
            let current_results = current_results.clone();
            let filter = filter.clone();
            let lazy_state = lazy_state.clone();
            let debounce_source_for_closure = debounce_source.clone();
            let query_str = parsed.query.clone();
            let tag = parsed.tag_filter.clone();
            // Capture the raw entry text at dispatch time for staleness detection.
            let raw_text_at_dispatch = entry.text().to_string();
            let search_entry_for_stale = search_entry_for_change.clone();
            let submenu_state = submenu_state.clone();

            // Schedule debounced search
            let source_id = gtk4::glib::timeout_add_local_once(
                std::time::Duration::from_millis(SEARCH_DEBOUNCE_MS),
                move || {
                    // Clear the source ID since we're now executing
                    *debounce_source_for_closure.borrow_mut() = None;

                    // A submenu or the picker took the list after this
                    // search was typed: its rows are not search results.
                    if submenu_state.borrow().active {
                        return;
                    }

                    // Search latency timing (keystroke path). The 50ms debounce
                    // precedes this closure; `dispatch_t` measures from query
                    // dispatch through IPC return to painted rows.
                    let dispatch_t = std::time::Instant::now();

                    let cfg = config.borrow();
                    let max_results = cfg.general.max_results;
                    drop(cfg);

                    // Try async path (daemon mode)
                    let receiver = {
                        let be = backend.borrow();
                        let f = filter.borrow();
                        let c = config.borrow();
                        be.query_async(&query_str, max_results, &f, &c, tag.as_deref())
                    };

                    if let Some(rx) = receiver {
                        // Daemon mode: results arrive asynchronously on the main loop.
                        // spawn_future_local runs the async block on the GTK main
                        // thread, so non-Send types (Rc, GTK widgets) are fine.
                        let results_list_cb = results_list.clone();
                        let current_results_cb = current_results.clone();
                        let lazy_state_cb = lazy_state.clone();
                        let query_for_highlight = query_str.clone();
                        let submenu_state_cb = submenu_state.clone();

                        gtk4::glib::spawn_future_local(async move {
                            if let Ok(result) = rx.await {
                                log::debug!(
                                    "search: dispatch→IPC return +{:.1?} ({} items)",
                                    dispatch_t.elapsed(),
                                    result.items.len()
                                );
                                // Discard stale results: the user has typed something new
                                // since this query was dispatched, or a submenu took the
                                // list (entering one empties the field, so the text alone
                                // can still match).
                                if search_entry_for_stale.text().as_str() != raw_text_at_dispatch
                                    || submenu_state_cb.borrow().active
                                {
                                    return;
                                }
                                let paint_t = std::time::Instant::now();
                                let initial_count = Self::show_results_paged(
                                    &results_list_cb,
                                    &current_results_cb,
                                    &lazy_state_cb,
                                    result.items,
                                    &query_for_highlight,
                                );
                                lazy_state_cb.borrow_mut().query = query_for_highlight;
                                crate::bench::results_shown(&raw_text_at_dispatch);
                                log::debug!(
                                    "search: paint {} rows +{:.1?} | total dispatch→paint +{:.1?}",
                                    initial_count,
                                    paint_t.elapsed(),
                                    dispatch_t.elapsed()
                                );
                            }
                        });
                    } else {
                        // Local mode (dmenu): synchronous search
                        let results = backend.borrow_mut().search_with_tag(
                            &query_str,
                            max_results,
                            &filter.borrow(),
                            &config.borrow(),
                            tag.as_deref(),
                        );

                        Self::show_results_paged(
                            &results_list,
                            &current_results,
                            &lazy_state,
                            results,
                            &query_str,
                        );
                        lazy_state.borrow_mut().query = query_str;
                    }
                },
            );

            *debounce_source.borrow_mut() = Some(source_id);
        });
    }

    /// Entry activate signal (Enter key in search entry).
    fn connect_search_activate(&self) {
        let results_list_for_activate = self.results_list.clone();
        let current_results_for_activate = self.current_results.clone();
        let lazy_state_for_activate = self.lazy_state.clone();
        let config_for_activate = self.config.clone();
        let backend_for_activate = self.backend.clone();
        let window_for_activate = self.window.clone();
        let submenu_state_for_activate = self.submenu_state.clone();
        let mode_label_for_activate = self.mode_label.clone();
        let hints_label_for_activate = self.hints_label.clone();
        let search_entry_for_activate = self.search_entry.clone();
        let is_dmenu_mode_for_activate = self.is_dmenu_mode;
        let print_mode_for_activate = self.print_mode;

        self.search_entry.connect_activate(move |entry| {
            // A typed command with arguments takes precedence over a fuzzy
            // match for the bare executable. For example, entering
            // `mpv VIDEO` must launch the complete command, not just `mpv`.
            // Keep this out of submenu/open-with state, where Enter has a
            // different meaning.
            if !is_dmenu_mode_for_activate
                && !print_mode_for_activate
                && !submenu_state_for_activate.borrow().active
                && config_for_activate.borrow().providers.commands
                && let Some(command) = launch::direct_command(&entry.text())
            {
                launch::run_direct(&command, &config_for_activate.borrow());
                window_for_activate.close();
                return;
            }

            let selected = results_list_for_activate
                .selected_row()
                .or_else(|| results_list_for_activate.row_at_index(0));

            // Handle the case where we have a selected item
            if let Some(row) = selected
                && Self::activate_result(
                    row.index() as usize,
                    &backend_for_activate,
                    &config_for_activate,
                    &submenu_state_for_activate,
                    &results_list_for_activate,
                    &current_results_for_activate,
                    &lazy_state_for_activate,
                    &mode_label_for_activate,
                    &hints_label_for_activate,
                    &search_entry_for_activate,
                    &window_for_activate,
                    is_dmenu_mode_for_activate,
                    print_mode_for_activate,
                )
            {
                return;
            }

            // No item selected/matched - in dmenu mode, output the typed text
            if is_dmenu_mode_for_activate {
                let text = entry.text();
                if !text.is_empty() {
                    println!("{}", text);
                    std::process::exit(0);
                }
            }
        });
    }

    /// Filter button signals.
    fn connect_filter_buttons(&self) {
        for (provider_type, button) in self.filter_buttons.borrow().iter() {
            let filter = self.filter.clone();
            let search_entry = self.search_entry.clone();
            let mode_label = self.mode_label.clone();
            let ptype = provider_type.clone();
            let descs = self.provider_descs.clone();

            button.connect_toggled(move |btn| {
                {
                    let mut f = filter.borrow_mut();
                    if btn.is_active() {
                        f.enable(ptype.clone());
                    } else {
                        f.disable(ptype.clone());
                    }
                }
                mode_label.set_label(&labels::mode_name(&filter.borrow(), &descs));
                search_entry
                    .set_placeholder_text(Some(&labels::placeholder(&filter.borrow(), &descs)));
                search_entry.emit_by_name::<()>("changed", &[]);
            });
        }
    }

    /// A click on a row (GTK4 lists activate on a single click) launches it.
    fn connect_row_activated(&self) {
        let current_results = self.current_results.clone();
        let config = self.config.clone();
        let backend = self.backend.clone();
        let window = self.window.clone();
        let submenu_state = self.submenu_state.clone();
        let results_list_for_click = self.results_list.clone();
        let mode_label = self.mode_label.clone();
        let hints_label = self.hints_label.clone();
        let search_entry = self.search_entry.clone();
        let lazy_state = self.lazy_state.clone();
        let print_mode = self.print_mode;

        self.results_list.connect_row_activated(move |_list, row| {
            // Unlike Enter, a click never exits the process in dmenu
            // mode: a finished item only closes the window.
            Self::activate_result(
                row.index() as usize,
                &backend,
                &config,
                &submenu_state,
                &results_list_for_click,
                &current_results,
                &lazy_state,
                &mode_label,
                &hints_label,
                &search_entry,
                &window,
                false,
                print_mode,
            );
        });
    }

    /// Activate the result at `index`, as Enter and a click both do.
    /// Inside the "Open with…" picker the row's application opens the file
    /// once (no persistence); a file whose type has no associated application
    /// opens the picker; an item with a submenu opens it; any other item runs
    /// its action, and the search refreshes if the window stays open.
    ///
    /// With `exit_in_dmenu` (Enter in dmenu mode) a finished item exits the
    /// process with 0 instead of only closing the window. With `print_mode`
    /// (`--print`) the item's text is written and the process exits, before
    /// any of the above; an item without text only notifies.
    ///
    /// Returns `false` only when there is no result at `index`.
    #[allow(clippy::too_many_arguments)]
    fn activate_result(
        index: usize,
        backend: &Rc<RefCell<SearchBackend>>,
        config: &Rc<RefCell<Config>>,
        submenu_state: &Rc<RefCell<SubmenuState>>,
        results_list: &ListBox,
        current_results: &Rc<RefCell<Vec<LaunchItem>>>,
        lazy_state: &Rc<RefCell<LazyLoadState>>,
        mode_label: &Label,
        hints_label: &Label,
        search_entry: &Entry,
        window: &ApplicationWindow,
        exit_in_dmenu: bool,
        print_mode: bool,
    ) -> bool {
        // A copy, so no borrow of the results outlives this statement: the
        // refresh at the end replaces them from inside the `changed` signal.
        let Some(item) = current_results.borrow().get(index).cloned() else {
            return false;
        };

        // `--print`: write the item's text and leave, instead of running,
        // opening a submenu or an action. An item without text was still
        // handled: Enter must not fall through to dmenu's typed-text exit.
        if print_mode {
            match launch::print_selection(&item, &config.borrow(), backend) {
                Ok(()) => std::process::exit(0),
                Err(message) => {
                    log::warn!("{message}");
                    crate::notify::notify("Nothing to print", &message);
                    return true;
                }
            }
        }

        // "Open with…" picker is active: the selected row is an
        // application. Open the file with it once (no persist).
        let open_with = submenu_state.borrow().open_with.clone();
        if let Some(ctx) = open_with {
            launch::pick_application(&item, &ctx, false, &config.borrow());
            if exit_in_dmenu {
                std::process::exit(0);
            }
            window.close();
            return true;
        }

        // A file whose type has no associated application: offer the
        // picker instead of the silent notify-only fallback.
        if let Some(path) = launch::filesearch_open_path(&item)
            && matches!(
                launch::resolve_default_handler(&path),
                HandlerResolution::NoAssociation
            )
        {
            Self::enter_open_with_picker(
                backend,
                &config.borrow(),
                submenu_state,
                results_list,
                current_results,
                lazy_state,
                mode_label,
                hints_label,
                search_entry,
                &path,
            );
            return true;
        }

        let submenu_result = submenu::request_for_item(&item).and_then(|request| {
            backend
                .borrow_mut()
                .query_submenu_actions(&request.provider_id, &request.data)
                .map(|actions| (item.name.clone(), actions))
        });

        if let Some((display_name, actions)) = submenu_result {
            Self::enter_submenu(
                submenu_state,
                results_list,
                current_results,
                lazy_state,
                mode_label,
                hints_label,
                search_entry,
                display_name,
                actions,
            );
        } else {
            // Not a submenu item - execute the command
            let should_close = launch::handle_item_action(&item, &config.borrow(), backend);
            if should_close {
                // In dmenu mode, exit with success code
                if exit_in_dmenu {
                    std::process::exit(0);
                }
                window.close();
            } else {
                // Trigger search refresh for updated widget state
                search_entry.emit_by_name::<()>("changed", &[]);
            }
        }
        true
    }
}
