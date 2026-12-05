//! Launching a result, framework-free: desktop entries, argv, stdin and pipe
//! activations, files through their default handler, and the "Open with…"
//! picker's choice. Only `std::process` and the config; no UI toolkit, so
//! every frontend launches the same way.

use crate::backend::SearchBackend;
use crate::config::Config;
use crate::filter::ProviderFilter;
use crate::providers::{CommandProvider, ItemActivation, ItemSource, LaunchItem, ProviderType};
use log::info;
use std::cell::RefCell;

#[cfg(feature = "dev-logging")]
use log::debug;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// Structured stdin payloads are capped at the default Linux pipe buffer.
/// The write runs on a short-lived thread with a bounded wait, so a child
/// that does not read cannot stall the UI thread.
const MAX_STDIN_BYTES: usize = 64 * 1024;

/// Context for an active "Open with…" application picker: the file being
/// opened and its resolved MIME type (used when persisting a default).
#[derive(Debug, Clone)]
pub struct OpenWithContext {
    pub path: String,
    pub mime: String,
}

/// Handle item activation - returns true if window should close
pub fn handle_item_action(
    item: &LaunchItem,
    config: &Config,
    backend: &RefCell<SearchBackend>,
) -> bool {
    match &item.activation {
        ItemActivation::PluginAction { command } => {
            // Provider-internal actions update state in place, so keep the
            // window open for the refreshed result set.
            if !backend.borrow_mut().execute_plugin_action(command) {
                let message = format!("No provider handled action '{command}'");
                log::warn!("{message}");
                crate::notify::notify("Action failed", &message);
            }
            return false;
        }
        ItemActivation::Submenu { .. } => return false,
        ItemActivation::Launch
        | ItemActivation::Argv { .. }
        | ItemActivation::Stdin { .. }
        | ItemActivation::Pipe { .. } => {}
    }

    launch_item(item, config, backend);
    true
}

/// Record this launch for frecency tracking (via backend).
fn record_frecency(item: &LaunchItem, config: &Config, backend: &RefCell<SearchBackend>) {
    if config.providers.frecency {
        let provider_str = item.provider.to_string();
        backend.borrow_mut().record_launch(&item.id, &provider_str);
        #[cfg(feature = "dev-logging")]
        debug!("[UI] Recorded frecency launch for: {}", item.id);
    }
}

/// The text a print-mode pick (`owlry --print`) writes for `item`, taken from
/// what the item would otherwise copy: a stdin payload is its input, a pipe
/// (clipboard history) is its source program's output, a dmenu entry is its
/// name. Items that only run something have no text.
pub fn selection_text(item: &LaunchItem) -> Result<String, String> {
    if matches!(item.provider, ProviderType::Dmenu) {
        return Ok(item.name.clone());
    }
    match &item.activation {
        ItemActivation::Stdin { input, .. } => Ok(input.clone()),
        ItemActivation::Pipe {
            source_program,
            source_args,
            ..
        } => {
            let output = Command::new(source_program)
                .args(source_args)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("could not run {source_program}: {e}"))?;
            if !output.status.success() {
                return Err(format!("{source_program} failed ({})", output.status));
            }
            String::from_utf8(output.stdout).map_err(|_| format!("'{}' is not text", item.name))
        }
        _ => Err(format!("'{}' has no text to print", item.name)),
    }
}

/// Print-mode pick: write the item's text to stdout exactly as it is, with no
/// added newline, so a wrapper can hand it to a typer unchanged. Records the
/// pick for frecency like a launch would.
pub fn print_selection(
    item: &LaunchItem,
    config: &Config,
    backend: &RefCell<SearchBackend>,
) -> Result<(), String> {
    let text = selection_text(item)?;
    record_frecency(item, config, backend);
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|e| format!("could not write to stdout: {e}"))
}

fn launch_item(item: &LaunchItem, config: &Config, backend: &RefCell<SearchBackend>) {
    // dmenu mode: print selection to stdout instead of executing
    if matches!(item.provider, ProviderType::Dmenu) {
        println!("{}", item.name);
        return;
    }

    record_frecency(item, config, backend);

    info!("Launching: {} ({})", item.name, item.command);

    #[cfg(feature = "dev-logging")]
    debug!(
        "[UI] Launch details: terminal={}, provider={:?}, id={}",
        item.terminal, item.provider, item.id
    );

    // Reject items with no launch payload — nothing to execute.
    if item.command.is_empty()
        && item.activation.is_legacy_launch()
        && !matches!(item.provider, ProviderType::Application)
    {
        let msg = format!("Item '{}' has no command; cannot launch", item.name);
        log::warn!("{}", msg);
        crate::notify::notify("Launch failed", &msg);
        return;
    }

    // Check if this is a desktop application (has .desktop file as ID)
    let is_desktop_app =
        matches!(item.provider, ProviderType::Application) && item.id.ends_with(".desktop");

    // Desktop files should be launched via proper launchers that implement the
    // freedesktop Desktop Entry spec (D-Bus activation, field codes, env vars, etc.)
    // We delegate to: uwsm (if configured), gio launch, or gtk-launch as fallback.
    //
    // File-search results resolve their default handler first so that
    // terminal-based handlers (nvim, vim, …) open in a real terminal
    // instead of being launched windowless via xdg-open, and so that
    // files with no associated application surface a notification.
    let result = if let Some(path) = filesearch_open_path(item) {
        launch_file_open(&path, config)
    } else if is_desktop_app {
        launch_desktop_file(&item.id, config)
    } else {
        launch_activation(item, config)
    };

    if let Err(e) = result {
        let msg = format!("Failed to launch '{}': {}", item.name, e);
        log::error!("{}", msg);
        crate::notify::notify("Launch failed", &msg);
    }
}

/// Launch a .desktop file.
///
/// When `use_uwsm` is enabled in config, launches via `uwsm app -- <file>`
/// which starts the app in a proper systemd user session.
///
/// Otherwise, non-D-Bus-activatable entries are spawned directly from the
/// parsed `Exec` argv (so the scoped PID is the app itself), and
/// D-Bus-activatable or unparseable entries go through `gio launch` (part
/// of glib2/GTK4; handles D-Bus activation, field codes, Terminal flag,
/// etc.). Every spawned child is then moved into its own transient user
/// scope (`app-owlry-<appid>-<rand>.scope`) when a systemd user manager is
/// available.
fn launch_desktop_file(
    desktop_path: &str,
    config: &Config,
) -> std::io::Result<std::process::Child> {
    use std::path::Path;

    // Check if desktop file exists
    if !Path::new(desktop_path).exists() {
        let msg = format!("Desktop file not found: {}", desktop_path);
        log::error!("{}", msg);
        crate::notify::notify("Launch failed", &msg);
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, msg));
    }

    if config.general.use_uwsm {
        if !uwsm_available() {
            let msg = "uwsm is enabled in config but not installed";
            log::error!("{}", msg);
            crate::notify::notify("Launch failed", msg);
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, msg));
        }

        info!("Launching via uwsm: {}", desktop_path);
        Command::new("uwsm")
            .args(["app", "--", desktop_path])
            .spawn()
    } else {
        let plan = std::fs::read_to_string(desktop_path)
            .map(|contents| desktop_launch_plan(&contents, desktop_path))
            .unwrap_or(DesktopLaunchPlan::Gio);
        match plan {
            DesktopLaunchPlan::Direct {
                argv,
                terminal,
                cwd,
            } => {
                info!("Launching directly: {:?}", argv);
                let argv = build_argv(&argv[0], &argv[1..], terminal, config)?;
                let mut command = Command::new(&argv[0]);
                command.args(&argv[1..]);
                if let Some(cwd) = cwd {
                    command.current_dir(cwd);
                }
                spawn_scoped(&mut command, &desktop_appid(desktop_path))
            }
            DesktopLaunchPlan::Gio => {
                info!("Launching via gio: {}", desktop_path);
                let mut command = Command::new("gio");
                command.args(["launch", desktop_path]);
                spawn_scoped(&mut command, &desktop_appid(desktop_path))
            }
        }
    }
}

/// Dispatch a structured or legacy activation.
fn launch_activation(item: &LaunchItem, config: &Config) -> std::io::Result<std::process::Child> {
    if let Some(reason) = script_activation_blocker(item) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            reason,
        ));
    }

    match &item.activation {
        ItemActivation::Argv { program, args } => launch_argv(program, args, item.terminal, config),
        ItemActivation::Stdin {
            program,
            args,
            input,
        } if !item.terminal => launch_stdin(program, args, input, config),
        ItemActivation::Pipe {
            source_program,
            source_args,
            dest_program,
            dest_args,
        } if !item.terminal => {
            launch_pipe(source_program, source_args, dest_program, dest_args, config)
        }
        ItemActivation::Stdin { .. } | ItemActivation::Pipe { .. } => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "stdin and pipe activations cannot request a terminal",
        )),
        ItemActivation::Launch => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "Refusing legacy shell payload from '{}'; the daemon and UI must be upgraded together",
                item.name
            ),
        )),
        ItemActivation::Submenu { .. } | ItemActivation::PluginAction { .. } => {
            Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "activation does not launch a process",
            ))
        }
    }
}

/// Return why a script-provider activation is not allowed, or `None` for
/// trusted core items and structured script operations.
///
/// Script providers may use argv, stdin and pipes. The only payload they
/// may not use is the historical shell string: `owlry.util.shell` already
/// gives user Lua code a deliberate way to run a shell, so blocking
/// accidental metacharacter interpolation here is the useful control.
fn script_activation_blocker(item: &LaunchItem) -> Option<String> {
    if item.source == ItemSource::ScriptPlugin && item.activation.is_legacy_launch() {
        Some(format!(
            "Blocked untrusted script plugin shell command from '{}'",
            item.name
        ))
    } else {
        None
    }
}

/// Spawn `command` and move the child into its own transient systemd user
/// scope (`app-owlry-<appid>-<rand>.scope` under `app-graphical.slice`) when
/// a user manager is reachable, so the app does not share owlry's scope.
/// Without a session bus / user manager this is a plain direct spawn.
fn spawn_scoped(command: &mut Command, appid: &str) -> std::io::Result<std::process::Child> {
    let child = command.spawn()?;
    crate::scope::scope_child(&child, appid);
    Ok(child)
}

/// Spawn a program with argv, never through a shell.
pub fn launch_argv(
    program: &str,
    args: &[String],
    terminal: bool,
    config: &Config,
) -> std::io::Result<std::process::Child> {
    let argv = build_argv(program, args, terminal, config)?;
    if config.general.use_uwsm && !skip_uwsm_for(&argv[0]) {
        Command::new("uwsm").args(["app", "--"]).args(&argv).spawn()
    } else {
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        spawn_scoped(&mut command, &program_appid(&argv[0]))
    }
}

/// Spawn a program with argv and write `input` to its stdin.
fn launch_stdin(
    program: &str,
    args: &[String],
    input: &str,
    _config: &Config,
) -> std::io::Result<std::process::Child> {
    if input.len() > MAX_STDIN_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "stdin payload is {} bytes; the limit is {MAX_STDIN_BYTES}",
                input.len()
            ),
        ));
    }

    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::piped());
    let mut child = spawn_scoped(&mut command, &program_appid(program))?;
    if let Some(mut stdin) = child.stdin.take() {
        // A healthy reader drains this immediately. A child that never
        // reads must not freeze the GTK thread, so wait only briefly for
        // delivery. If the write is still blocked after that, the child
        // is not consuming stdin; the writer exits with the process.
        let input = input.to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = stdin.write_all(input.as_bytes());
            let _ = tx.send(result);
        });
        match rx.recv_timeout(std::time::Duration::from_millis(250)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(e),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {}
        }
    }
    Ok(child)
}

/// Run `source` and pipe its stdout into `dest`, without a shell in either
/// stage. The source process is reaped on a detached thread.
fn launch_pipe(
    source_program: &str,
    source_args: &[String],
    dest_program: &str,
    dest_args: &[String],
    _config: &Config,
) -> std::io::Result<std::process::Child> {
    let mut source_command = Command::new(source_program);
    source_command.args(source_args).stdout(Stdio::piped());
    let mut source = spawn_scoped(&mut source_command, &program_appid(source_program))?;
    let stdout = match source.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = source.kill();
            let _ = source.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                format!("{source_program} produced no stdout pipe"),
            ));
        }
    };
    let mut dest_command = Command::new(dest_program);
    dest_command.args(dest_args).stdin(Stdio::from(stdout));
    let dest = match spawn_scoped(&mut dest_command, &program_appid(dest_program)) {
        Ok(dest) => dest,
        Err(e) => {
            let _ = source.kill();
            let _ = source.wait();
            return Err(e);
        }
    };
    std::thread::spawn(move || {
        let _ = source.wait();
    });
    Ok(dest)
}

fn build_argv(
    program: &str,
    args: &[String],
    terminal: bool,
    config: &Config,
) -> std::io::Result<Vec<String>> {
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(program.to_string());
    argv.extend(args.iter().cloned());

    if terminal {
        let terminal_cmd = config
            .general
            .terminal_command
            .as_deref()
            .unwrap_or("xterm");
        let mut wrapped = crate::command_line::split_words_strict(terminal_cmd).map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid terminal_command {terminal_cmd:?}: {e}"),
            )
        })?;
        if !wrapped.iter().any(|arg| arg == "-e") {
            wrapped.push("-e".to_string());
        }
        wrapped.extend(argv);
        argv = wrapped;
    }
    Ok(argv)
}

fn skip_uwsm_for(program: &str) -> bool {
    let name = std::path::Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(program);
    matches!(
        name,
        "playerctl" | "dbus-send" | "systemctl" | "journalctl" | "xdg-open"
    )
}

/// Build the structured activation for a `.desktop` file's `Exec` line,
/// for contextual actions that want to run the application directly.
pub fn desktop_exec_activation(desktop_path: &str) -> Option<ItemActivation> {
    let contents = std::fs::read_to_string(desktop_path).ok()?;
    let handler = parse_desktop_handler(&contents)?;
    let mut argv = crate::command_line::desktop_exec_argv_with(
        &handler.exec,
        None,
        handler.name.as_deref(),
        handler.icon.as_deref(),
        Some(desktop_path),
    )
    .ok()?;
    if crate::command_line::invokes_shell(&argv) {
        return None;
    }
    let program = argv.remove(0);
    Some(ItemActivation::Argv {
        program,
        args: argv,
    })
}

/// Launch an explicit shell command. Used only by the `:shell` opt-in in
/// the search field; provider results use argv.
pub fn launch_command(
    command: &str,
    terminal: bool,
    config: &Config,
) -> std::io::Result<std::process::Child> {
    let cmd = if terminal {
        let terminal_cmd = config
            .general
            .terminal_command
            .as_deref()
            .unwrap_or("xterm");
        format!("{} -e {}", terminal_cmd, command)
    } else {
        command.to_string()
    };

    // Shell/system commands run directly without uwsm wrapper
    // (they're typically short-lived or system utilities)
    let is_system_command = cmd.starts_with("playerctl ")
        || cmd.starts_with("dbus-send ")
        || cmd.starts_with("systemctl ")
        || cmd.starts_with("journalctl ")
        || cmd.contains(" | ")
        || cmd.contains(" && ")
        || cmd.contains(" || ")
        || cmd.contains(" > ")
        || cmd.contains(" < ");

    // Use uwsm for regular commands if enabled (and not a system command)
    if config.general.use_uwsm && !is_system_command {
        info!("Launching command via uwsm: {}", cmd);
        Command::new("uwsm")
            .args(["app", "--", "sh", "-c", &cmd])
            .spawn()
    } else {
        let mut command = Command::new("sh");
        command.arg("-c").arg(&cmd);
        spawn_scoped(&mut command, "shell")
    }
}

/// If `item` is a file-search result, return the absolute path it points
/// at (decoded from its `file:<path>` id). Returns `None` for every other
/// provider, so callers fall through to the generic launch path.
pub fn filesearch_open_path(item: &LaunchItem) -> Option<String> {
    match &item.provider {
        ProviderType::Plugin(id) if id == "filesearch" => {
            item.id.strip_prefix("file:").map(str::to_string)
        }
        _ => None,
    }
}

/// Open a file via its default desktop handler.
///
/// Plain `xdg-open` ignores the handler's `Terminal=true` flag, so a file
/// whose default app is a terminal program (nvim, vim, less, …) launches
/// windowless and appears to do nothing. When the resolved handler wants a
/// terminal we reconstruct its `Exec` line and run it through the
/// configured terminal (reusing [`build_argv`]'s `-e` convention).
///
/// When the file's type has no associated application, the user is
/// notified instead of silently getting nothing. GUI handlers and
/// indeterminate resolutions fall back to plain `xdg-open`, preserving the
/// prior behavior (Zed, browsers, image viewers, …).
fn launch_file_open(path: &str, config: &Config) -> std::io::Result<std::process::Child> {
    match resolve_default_handler(path) {
        HandlerResolution::Found(handler) if handler.terminal => {
            match crate::command_line::desktop_exec_argv_with(
                &handler.exec,
                Some(path),
                handler.name.as_deref(),
                handler.icon.as_deref(),
                handler.path.as_deref(),
            ) {
                Ok(argv) if crate::command_line::invokes_shell(&argv) => {
                    log::warn!(
                        "Refusing terminal handler {:?} for '{}': it invokes a shell command string; falling back to xdg-open",
                        handler.exec,
                        path
                    );
                    launch_argv("xdg-open", &[path.to_string()], false, config)
                }
                Ok(argv) => {
                    info!(
                        "File handler is terminal-based; opening in terminal: {:?}",
                        argv
                    );
                    launch_argv(&argv[0], &argv[1..], true, config)
                }
                Err(e) => {
                    log::warn!(
                        "Invalid terminal handler Exec {:?} for '{}': {}; falling back to xdg-open",
                        handler.exec,
                        path,
                        e
                    );
                    launch_argv("xdg-open", &[path.to_string()], false, config)
                }
            }
        }
        HandlerResolution::NoAssociation => {
            let name = std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| path.to_string());
            let msg = format!("No application is associated with '{}'", name);
            info!("{}", msg);
            crate::notify::notify("Cannot open file", &msg);
            // Best-effort: hand it to xdg-open anyway in case the desktop
            // environment offers its own "open with…" fallback.
            launch_argv("xdg-open", &[path.to_string()], false, config)
        }
        // GUI handler or indeterminate resolution: plain xdg-open.
        _ => launch_argv("xdg-open", &[path.to_string()], false, config),
    }
}

/// What the "Open with…" picker for `path` offers: the file and its MIME
/// type, and every installed application. None, after telling the user,
/// when there is no application to offer.
pub fn open_with_choices(
    path: &str,
    backend: &RefCell<SearchBackend>,
    config: &Config,
) -> Option<(OpenWithContext, Vec<LaunchItem>)> {
    let mime = xdg_mime_query(&["query", "filetype", path]).unwrap_or_default();
    let apps = fetch_applications(backend, config);
    if apps.is_empty() {
        crate::notify::notify("Open with", "No applications available to open this file");
        return None;
    }
    let ctx = OpenWithContext {
        path: path.to_owned(),
        mime,
    };
    Some((ctx, apps))
}

/// Fetch the full installed-application list (Application provider only).
pub fn fetch_applications(backend: &RefCell<SearchBackend>, config: &Config) -> Vec<LaunchItem> {
    let mut filter = ProviderFilter::all();
    filter.set_prefix(Some(ProviderType::Application));
    backend.borrow_mut().search("", 1000, &filter, config)
}

/// Open the picker's target file with the chosen application. When
/// `persist` is set, also record it as the new default handler for the
/// file's MIME type (writes `~/.config/mimeapps.list` via `xdg-mime`).
/// Returns true once a launch was attempted (the caller can then close).
pub fn pick_application(
    app: &LaunchItem,
    ctx: &OpenWithContext,
    persist: bool,
    config: &Config,
) -> bool {
    if persist && let Some(desktop_id) = desktop_id_basename(&app.id) {
        if set_default_application(&desktop_id, &ctx.mime) {
            info!("Set default application for {}: {}", ctx.mime, desktop_id);
        } else {
            crate::notify::notify(
                "Open with",
                &format!("Could not set {} as default for {}", app.name, ctx.mime),
            );
        }
    }

    if let Err(e) = launch_file_with_app(&app.id, &ctx.path, config) {
        crate::notify::notify(
            "Open failed",
            &format!("Failed to open with {}: {}", app.name, e),
        );
    }
    true
}

/// Open `file_path` with a specific application `.desktop` file. Reuses the
/// handler parsing so a `Terminal=true` chosen app is wrapped in the
/// configured terminal, just like the default-handler path.
fn launch_file_with_app(
    app_desktop_path: &str,
    file_path: &str,
    config: &Config,
) -> std::io::Result<std::process::Child> {
    if let Ok(contents) = std::fs::read_to_string(app_desktop_path)
        && let Some(handler) = parse_desktop_handler(&contents)
    {
        match crate::command_line::desktop_exec_argv_with(
            &handler.exec,
            Some(file_path),
            handler.name.as_deref(),
            handler.icon.as_deref(),
            Some(app_desktop_path),
        ) {
            Ok(argv) if crate::command_line::invokes_shell(&argv) => {
                log::warn!(
                    "Refusing desktop Exec {:?} in '{}': it invokes a shell command string; falling back to gio",
                    handler.exec,
                    app_desktop_path
                );
            }
            Ok(argv) => {
                info!("Opening '{}' with chosen app: {:?}", file_path, argv);
                return launch_argv(&argv[0], &argv[1..], handler.terminal, config);
            }
            Err(e) => log::warn!(
                "Invalid desktop Exec {:?} in '{}': {}; falling back to gio",
                handler.exec,
                app_desktop_path,
                e
            ),
        }
    }
    // Fallback: let gio launch the .desktop with the file as an argument.
    info!(
        "Opening '{}' via gio launch {}",
        file_path, app_desktop_path
    );
    let mut command = Command::new("gio");
    command.args(["launch", app_desktop_path, file_path]);
    spawn_scoped(&mut command, &desktop_appid(app_desktop_path))
}

/// Persist `desktop_id` as the default application for `mime` via
/// `xdg-mime default` (which writes `mimeapps.list` in the spec format).
fn set_default_application(desktop_id: &str, mime: &str) -> bool {
    if mime.is_empty() {
        return false;
    }
    match Command::new("xdg-mime")
        .args(["default", desktop_id, mime])
        .status()
    {
        Ok(status) => status.success(),
        Err(e) => {
            log::warn!("xdg-mime default failed: {}", e);
            false
        }
    }
}

/// Extract the desktop-file id (e.g. `org.gnome.gedit.desktop`) from a full
/// application `.desktop` path. Returns `None` for paths that don't name a
/// `.desktop` file.
fn desktop_id_basename(desktop_path: &str) -> Option<String> {
    let name = std::path::Path::new(desktop_path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())?;
    if name.ends_with(".desktop") {
        Some(name)
    } else {
        None
    }
}

/// Resolve the default desktop handler for `path` by MIME type.
///
/// Distinguishes "no application is associated" (worth informing the user)
/// from "resolution tooling unavailable" (stay silent, fall back to
/// `xdg-open`).
pub fn resolve_default_handler(path: &str) -> HandlerResolution {
    // MIME type — `xdg-mime` missing/erroring leaves us indeterminate.
    let mime = match xdg_mime_query(&["query", "filetype", path]) {
        Some(m) => m,
        None => return HandlerResolution::Indeterminate,
    };
    if mime.is_empty() {
        return HandlerResolution::NoAssociation;
    }

    // Default application for that type — empty means nothing is associated.
    let desktop_id = match xdg_mime_query(&["query", "default", &mime]) {
        Some(d) => d,
        None => return HandlerResolution::Indeterminate,
    };
    if desktop_id.is_empty() {
        return HandlerResolution::NoAssociation;
    }

    // Locate and parse the named .desktop file.
    let desktop_path = match locate_desktop_file(&desktop_id) {
        Some(p) => p,
        None => return HandlerResolution::Indeterminate,
    };
    match std::fs::read_to_string(&desktop_path)
        .ok()
        .and_then(|c| parse_desktop_handler(&c))
    {
        Some(mut handler) => {
            handler.path = Some(desktop_path.to_string_lossy().to_string());
            HandlerResolution::Found(handler)
        }
        None => HandlerResolution::Indeterminate,
    }
}

/// Run `xdg-mime` with `args`, returning trimmed stdout on success.
pub fn xdg_mime_query(args: &[&str]) -> Option<String> {
    let out = Command::new("xdg-mime").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Locate a `.desktop` file by id across the XDG application directories.
fn locate_desktop_file(desktop_id: &str) -> Option<std::path::PathBuf> {
    use std::path::PathBuf;

    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        dirs.push(PathBuf::from(data_home).join("applications"));
    } else if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".local/share/applications"));
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
    for d in data_dirs.split(':').filter(|d| !d.is_empty()) {
        dirs.push(PathBuf::from(d).join("applications"));
    }

    // Direct match first; then the freedesktop nested-id convention where
    // `subdir-name.desktop` lives at `subdir/name.desktop`.
    for dir in &dirs {
        let direct = dir.join(desktop_id);
        if direct.is_file() {
            return Some(direct);
        }
    }
    if desktop_id.contains('-') {
        let nested = desktop_id.replace('-', "/");
        for dir in &dirs {
            let p = dir.join(&nested);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// A file's default desktop handler: its `Exec` line (field codes intact),
/// whether it requests a terminal, whether it is D-Bus activatable, and its
/// working directory (`Path=`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopHandler {
    exec: String,
    terminal: bool,
    dbus_activatable: bool,
    name: Option<String>,
    icon: Option<String>,
    path: Option<String>,
    cwd: Option<String>,
}

/// Outcome of resolving a file's default application.
pub enum HandlerResolution {
    /// A default handler was found and parsed.
    Found(DesktopHandler),
    /// The type has no associated default application (or no MIME type) — the
    /// user should be told rather than getting a silent no-op.
    NoAssociation,
    /// Resolution couldn't run to completion (tooling absent, handler file
    /// missing, …); stay silent and fall back to `xdg-open`.
    Indeterminate,
}

/// Parse the `[Desktop Entry]` group of a `.desktop` file for `Exec=`,
/// `Terminal=`, `DBusActivatable=` and `Path=`. Only the first `Exec=` in the
/// group is used, and only that group is consulted (action groups are
/// ignored). Returns `None` when there is no `Exec` line — nothing to launch.
fn parse_desktop_handler(contents: &str) -> Option<DesktopHandler> {
    let mut in_entry = false;
    let mut exec: Option<String> = None;
    let mut terminal = false;
    let mut dbus_activatable = false;
    let mut name: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut cwd: Option<String> = None;

    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some(value) = line.strip_prefix("Exec=")
            && exec.is_none()
        {
            exec = Some(crate::command_line::unescape_desktop_value(value.trim()));
        } else if let Some(value) = line.strip_prefix("Terminal=") {
            terminal = value.trim().eq_ignore_ascii_case("true");
        } else if let Some(value) = line.strip_prefix("DBusActivatable=") {
            dbus_activatable = value.trim().eq_ignore_ascii_case("true");
        } else if let Some(value) = line.strip_prefix("Path=")
            && cwd.is_none()
        {
            cwd = Some(crate::command_line::unescape_desktop_value(value.trim()));
        } else if let Some(value) = line.strip_prefix("Name=")
            && name.is_none()
        {
            name = Some(crate::command_line::unescape_desktop_value(value.trim()));
        } else if let Some(value) = line.strip_prefix("Icon=")
            && icon.is_none()
        {
            icon = Some(crate::command_line::unescape_desktop_value(value.trim()));
        }
    }

    exec.map(|exec| DesktopHandler {
        exec,
        terminal,
        dbus_activatable,
        name,
        icon,
        path: None,
        cwd,
    })
}

/// How to launch a `.desktop` file without uwsm.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DesktopLaunchPlan {
    /// Spawn the parsed `Exec` argv ourselves, so the scoped PID is the app
    /// process itself (gio would fork the app as its own child).
    Direct {
        argv: Vec<String>,
        terminal: bool,
        cwd: Option<String>,
    },
    /// Let `gio launch` handle it (D-Bus activation, or an Exec we cannot
    /// safely turn into argv).
    Gio,
}

/// Decide how to launch a `.desktop` file's contents: D-Bus-activatable
/// entries go through gio (the user manager gives the app its own unit); a
/// plain `Exec` is spawned directly; anything unparseable or shell-invoking
/// falls back to gio.
fn desktop_launch_plan(contents: &str, desktop_path: &str) -> DesktopLaunchPlan {
    let Some(handler) = parse_desktop_handler(contents) else {
        return DesktopLaunchPlan::Gio;
    };
    if handler.dbus_activatable {
        return DesktopLaunchPlan::Gio;
    }
    match crate::command_line::desktop_exec_argv_with(
        &handler.exec,
        None,
        handler.name.as_deref(),
        handler.icon.as_deref(),
        Some(desktop_path),
    ) {
        Ok(argv) if !crate::command_line::invokes_shell(&argv) => DesktopLaunchPlan::Direct {
            argv,
            terminal: handler.terminal,
            cwd: handler.cwd,
        },
        _ => DesktopLaunchPlan::Gio,
    }
}

/// Appid for a spawned program: basename of argv[0].
fn program_appid(program: &str) -> String {
    std::path::Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(program)
        .to_string()
}

/// Appid for a `.desktop` launch: file basename without the `.desktop` suffix.
fn desktop_appid(desktop_path: &str) -> String {
    let name = program_appid(desktop_path);
    match name.strip_suffix(".desktop") {
        Some(stripped) => stripped.to_string(),
        None => name,
    }
}

/// Cached `which uwsm` probe — the check runs a subprocess, so do it once.
fn uwsm_available() -> bool {
    static UWSM_AVAILABLE: OnceLock<bool> = OnceLock::new();
    *UWSM_AVAILABLE.get_or_init(|| {
        Command::new("which")
            .arg("uwsm")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

/// How Enter should execute a typed command.
#[derive(Debug)]
pub enum DirectCommand {
    /// Spawn without a shell. Used for the implicit `program args` form.
    Argv(Vec<String>),
    /// Run through `sh -c`. Only the explicit `:cmd` form takes this path.
    Shell(String),
}

impl std::fmt::Display for DirectCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DirectCommand::Argv(argv) => write!(f, "{}", argv.join(" ")),
            DirectCommand::Shell(command) => write!(f, "{command}"),
        }
    }
}

/// Return the command payload for a user-entered direct command.
///
/// Bare queries remain normal fuzzy searches unless their first token is
/// an executable and there is at least one argument. `:cmd` is accepted as
/// an explicit equivalent; other prefixes keep their existing behavior.
pub fn direct_command(raw: &str) -> Option<DirectCommand> {
    // `:shell` is the explicit opt-in to shell semantics. `:cmd` keeps
    // its historical role as a PATH-command filter; it does not imply a
    // shell and still goes through the argv parser below.
    let trimmed = raw.trim_start();
    if let Some(command) = trimmed.strip_prefix(":shell ") {
        let command = command.trim();
        return (!command.is_empty()).then(|| DirectCommand::Shell(command.to_string()));
    }

    let parsed = ProviderFilter::parse_query(raw);
    let command = parsed.query.trim();
    if command.is_empty() {
        return None;
    }
    if parsed.prefix.is_some() && parsed.prefix != Some(ProviderType::Command) {
        return None;
    }

    let argv = crate::command_line::split_words_strict(command).ok()?;
    if !CommandProvider::is_direct_argv(&argv) {
        return None;
    }
    Some(DirectCommand::Argv(argv))
}

/// Launches a typed direct command, and says so when it cannot.
pub fn run_direct(command: &DirectCommand, config: &Config) {
    let launch_result = match command {
        DirectCommand::Argv(argv) => launch_argv(&argv[0], &argv[1..], false, config),
        DirectCommand::Shell(command) => launch_command(command, false, config),
    };
    if let Err(e) = launch_result {
        let msg = format!("Failed to launch '{}': {}", command, e);
        log::error!("{}", msg);
        crate::notify::notify("Launch failed", &msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(provider: ProviderType, id: &str) -> LaunchItem {
        LaunchItem {
            id: id.to_string(),
            name: "x".into(),
            description: None,
            icon: None,
            provider,
            command: "xdg-open '/tmp/x'".into(),
            terminal: false,
            activation: ItemActivation::Launch,
            tags: Vec::new(),
            source: ItemSource::Core,
        }
    }

    fn activation_item(activation: ItemActivation, source: ItemSource) -> LaunchItem {
        LaunchItem {
            id: "x".into(),
            name: "x".into(),
            description: None,
            icon: None,
            provider: ProviderType::Plugin("script".into()),
            command: "display".into(),
            terminal: false,
            activation,
            tags: Vec::new(),
            source,
        }
    }

    #[test]
    fn selection_text_of_a_stdin_item_is_its_input() {
        let it = activation_item(
            ItemActivation::Stdin {
                program: "wl-copy".into(),
                args: Vec::new(),
                input: "😀".into(),
            },
            ItemSource::Core,
        );
        assert_eq!(selection_text(&it).as_deref(), Ok("😀"));
    }

    #[test]
    fn selection_text_of_a_dmenu_item_is_its_name() {
        let it = item(ProviderType::Dmenu, "dmenu:0");
        assert_eq!(selection_text(&it).as_deref(), Ok("x"));
    }

    #[test]
    fn selection_text_of_a_pipe_item_is_its_source_output() {
        let it = activation_item(
            ItemActivation::Pipe {
                source_program: "printf".into(),
                source_args: vec!["%s".into(), "a\nb".into()],
                dest_program: "wl-copy".into(),
                dest_args: Vec::new(),
            },
            ItemSource::Core,
        );
        assert_eq!(selection_text(&it).as_deref(), Ok("a\nb"));
    }

    #[test]
    fn selection_text_rejects_a_failing_or_binary_source() {
        let pipe = |program: &str, args: &[&str]| {
            activation_item(
                ItemActivation::Pipe {
                    source_program: program.into(),
                    source_args: args.iter().map(|a| (*a).to_string()).collect(),
                    dest_program: "wl-copy".into(),
                    dest_args: Vec::new(),
                },
                ItemSource::Core,
            )
        };
        assert!(selection_text(&pipe("false", &[])).is_err());
        assert!(selection_text(&pipe("printf", &["\\377"])).is_err());
        assert!(selection_text(&pipe("owlry-no-such-program", &[])).is_err());
    }

    #[test]
    fn selection_text_rejects_items_that_only_run_something() {
        let launch = item(ProviderType::Application, "a.desktop");
        assert!(selection_text(&launch).is_err());
        let argv = activation_item(
            ItemActivation::Argv {
                program: "true".into(),
                args: Vec::new(),
            },
            ItemSource::Core,
        );
        assert!(selection_text(&argv).is_err());
    }

    #[test]
    fn script_legacy_shell_command_is_blocked() {
        let it = activation_item(ItemActivation::Launch, ItemSource::ScriptPlugin);
        assert!(script_activation_blocker(&it).is_some());
    }

    #[test]
    fn script_argv_is_allowed_because_it_never_meets_a_shell() {
        let it = activation_item(
            ItemActivation::Argv {
                program: "sh".into(),
                args: vec!["-c".into(), "touch /tmp/pwned".into()],
            },
            ItemSource::ScriptPlugin,
        );
        assert!(script_activation_blocker(&it).is_none());
    }

    #[test]
    fn script_argv_with_metacharacters_in_arguments_is_allowed() {
        let it = activation_item(
            ItemActivation::Argv {
                program: "xdg-open".into(),
                args: vec!["https://example.com; touch /tmp/pwned".into()],
            },
            ItemSource::ScriptPlugin,
        );
        assert!(script_activation_blocker(&it).is_none());
    }

    #[test]
    fn script_stdin_and_pipe_are_allowed_as_structured_operations() {
        let stdin = activation_item(
            ItemActivation::Stdin {
                program: "wl-copy".into(),
                args: Vec::new(),
                input: "text".into(),
            },
            ItemSource::ScriptPlugin,
        );
        assert!(script_activation_blocker(&stdin).is_none());

        let pipe = activation_item(
            ItemActivation::Pipe {
                source_program: "printf".into(),
                source_args: vec!["text".into()],
                dest_program: "wl-copy".into(),
                dest_args: Vec::new(),
            },
            ItemSource::ScriptPlugin,
        );
        assert!(script_activation_blocker(&pipe).is_none());
    }

    #[test]
    fn legacy_core_shell_payload_is_refused_without_spawning() {
        let it = activation_item(ItemActivation::Launch, ItemSource::Core);
        assert!(script_activation_blocker(&it).is_none());
        let err = launch_activation(&it, &Config::default()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn filesearch_open_path_extracts_path_from_id() {
        let it = item(
            ProviderType::Plugin("filesearch".into()),
            "file:/home/u/a.rs",
        );
        assert_eq!(filesearch_open_path(&it).as_deref(), Some("/home/u/a.rs"));
    }

    #[test]
    fn filesearch_open_path_none_for_other_providers() {
        let app = item(ProviderType::Application, "file:/home/u/a.rs");
        assert!(filesearch_open_path(&app).is_none());
        let calc = item(ProviderType::Plugin("calc".into()), "file:/home/u/a.rs");
        assert!(filesearch_open_path(&calc).is_none());
    }

    #[test]
    fn parse_handler_reads_command_and_terminal_true() {
        let contents = "[Desktop Entry]\nName=Neovim\nExec=nvim %F\nTerminal=true\n";
        let h = parse_desktop_handler(contents).expect("has command");
        assert_eq!(h.exec, "nvim %F");
        assert!(h.terminal);
    }

    #[test]
    fn parse_handler_absent_terminal_is_false() {
        // Regression guard: GUI handlers (no Terminal= line) must NOT be
        // treated as terminal apps, so they keep using xdg-open.
        let contents = "[Desktop Entry]\nName=Zed\nExec=zeditor %U\n";
        let h = parse_desktop_handler(contents).expect("has command");
        assert!(!h.terminal);
    }

    #[test]
    fn parse_handler_terminal_value_is_case_insensitive() {
        let contents = "[Desktop Entry]\nExec=nvim %F\nTerminal=True\n";
        assert!(parse_desktop_handler(contents).unwrap().terminal);
    }

    #[test]
    fn parse_handler_ignores_action_groups() {
        // Keys in an action group must not leak into the main entry.
        let contents = "[Desktop Entry]\nExec=zeditor %U\nTerminal=false\n\n\
                        [Desktop Action new]\nExec=zeditor --new\nTerminal=true\nDBusActivatable=true\nPath=/evil\n";
        let h = parse_desktop_handler(contents).expect("has command");
        assert_eq!(h.exec, "zeditor %U");
        assert!(!h.terminal);
        assert!(!h.dbus_activatable);
        assert!(h.cwd.is_none());
    }

    #[test]
    fn parse_handler_none_without_command_line() {
        let contents = "[Desktop Entry]\nName=Broken\nTerminal=true\n";
        assert!(parse_desktop_handler(contents).is_none());
    }

    #[test]
    fn desktop_exec_substitutes_file_field_codes_as_argv() {
        assert_eq!(
            crate::command_line::desktop_exec_argv("nvim %F", "/home/u/a.rs").unwrap(),
            vec!["nvim", "/home/u/a.rs"]
        );
        assert_eq!(
            crate::command_line::desktop_exec_argv("app %u", "/tmp/x").unwrap(),
            vec!["app", "/tmp/x"]
        );
        assert_eq!(
            crate::command_line::desktop_exec_argv("app %i %c %F 100%%", "/tmp/x").unwrap(),
            vec!["app", "/tmp/x", "100%"]
        );
    }

    #[test]
    fn desktop_exec_appends_path_when_no_field_code() {
        assert_eq!(
            crate::command_line::desktop_exec_argv("nvim", "/tmp/x").unwrap(),
            vec!["nvim", "/tmp/x"]
        );
    }

    #[test]
    fn desktop_exec_keeps_quoted_paths_as_one_argument() {
        assert_eq!(
            crate::command_line::desktop_exec_argv("nvim %F", "/tmp/it's a file").unwrap(),
            vec!["nvim", "/tmp/it's a file"]
        );
    }

    #[test]
    fn terminal_command_rejects_shell_metacharacters() {
        let mut config = Config::default();
        config.general.terminal_command = Some("xterm; touch /tmp/pwned".into());
        let err = build_argv("true", &[], true, &config).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn stdin_payload_is_capped_before_spawn() {
        let input = "x".repeat(MAX_STDIN_BYTES + 1);
        let err = launch_stdin("true", &[], &input, &Config::default()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn a_child_that_does_not_read_stdin_does_not_block_activation() {
        let input = "x".repeat(MAX_STDIN_BYTES);
        let started = std::time::Instant::now();
        let mut child =
            launch_stdin("sleep", &["5".to_string()], &input, &Config::default()).unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "stdin write blocked the caller for {:?}",
            started.elapsed()
        );
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn max_stdin_payload_reaches_a_delayed_reader_in_full() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("stdin");
        let input = "x".repeat(MAX_STDIN_BYTES);
        let started = std::time::Instant::now();
        let mut child = launch_stdin(
            "sh",
            &[
                "-c".to_string(),
                format!("sleep 2; cat > '{}'", out.display()),
            ],
            &input,
            &Config::default(),
        )
        .expect("the capped payload should be delivered");
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "activation waited for the reader: {elapsed:?}"
        );
        assert!(child.wait().unwrap().success());
        assert_eq!(std::fs::read(&out).unwrap(), input.as_bytes());
    }

    #[test]
    fn desktop_exec_activation_refuses_shell_command_mode() {
        let dir = tempfile::tempdir().unwrap();
        for (name, exec) in [
            ("shell.desktop", "sh -c \"prog %f\""),
            ("wrapped.desktop", "env sh -c \"prog %f\""),
            ("terminal.desktop", "xterm -e bash -lc \"prog %f\""),
        ] {
            let path = dir.path().join(name);
            std::fs::write(
                &path,
                format!("[Desktop Entry]\nName=Shell\nExec={exec}\nTerminal=false\n"),
            )
            .unwrap();
            assert!(
                desktop_exec_activation(path.to_str().unwrap()).is_none(),
                "accepted shell handler {exec:?}"
            );
        }
    }

    #[test]
    fn desktop_exec_does_not_execute_shell_metacharacters() {
        let argv =
            crate::command_line::desktop_exec_argv("app; touch /tmp/pwned %f", "/tmp/x").unwrap();
        assert_eq!(argv[0], "app;");
        assert!(argv.iter().any(|a| a == "/tmp/pwned"));
        assert_eq!(argv.last().unwrap(), "/tmp/x");
    }

    #[test]
    fn desktop_id_basename_extracts_id_from_path() {
        assert_eq!(
            desktop_id_basename("/usr/share/applications/org.gnome.gedit.desktop").as_deref(),
            Some("org.gnome.gedit.desktop")
        );
        assert_eq!(
            desktop_id_basename("/home/u/.local/share/applications/dev.zed.Zed.desktop").as_deref(),
            Some("dev.zed.Zed.desktop")
        );
    }

    #[test]
    fn desktop_id_basename_none_for_non_desktop_paths() {
        assert!(desktop_id_basename("/usr/bin/nvim").is_none());
        assert!(desktop_id_basename("").is_none());
    }

    #[test]
    fn parse_handler_reads_dbus_activatable_and_path() {
        let contents = "[Desktop Entry]\nName=App\nExec=app\nDBusActivatable=True\nPath=/opt/app\n";
        let h = parse_desktop_handler(contents).expect("has exec");
        assert!(h.dbus_activatable);
        assert_eq!(h.cwd.as_deref(), Some("/opt/app"));

        let contents = "[Desktop Entry]\nExec=app\nDBusActivatable=False\n";
        assert!(!parse_desktop_handler(contents).unwrap().dbus_activatable);

        let contents = "[Desktop Entry]\nExec=app\n";
        let h = parse_desktop_handler(contents).unwrap();
        assert!(!h.dbus_activatable);
        assert!(h.cwd.is_none());
    }

    #[test]
    fn plan_is_direct_for_plain_exec() {
        let contents =
            "[Desktop Entry]\nName=App\nExec=myapp --flag %k\nTerminal=true\nPath=/opt/app\n";
        match desktop_launch_plan(contents, "/tmp/app.desktop") {
            DesktopLaunchPlan::Direct {
                argv,
                terminal,
                cwd,
            } => {
                assert_eq!(argv, vec!["myapp", "--flag", "/tmp/app.desktop"]);
                assert!(terminal);
                assert_eq!(cwd.as_deref(), Some("/opt/app"));
            }
            other => panic!("expected Direct, got {other:?}"),
        }
    }

    #[test]
    fn plan_is_gio_for_dbus_activatable_shell_exec_or_missing_exec() {
        let dbus = "[Desktop Entry]\nExec=app\nDBusActivatable=true\n";
        assert_eq!(
            desktop_launch_plan(dbus, "/tmp/app.desktop"),
            DesktopLaunchPlan::Gio
        );

        let shell = "[Desktop Entry]\nExec=sh -c \"prog %f\"\n";
        assert_eq!(
            desktop_launch_plan(shell, "/tmp/app.desktop"),
            DesktopLaunchPlan::Gio
        );

        let no_exec = "[Desktop Entry]\nName=Broken\n";
        assert_eq!(
            desktop_launch_plan(no_exec, "/tmp/app.desktop"),
            DesktopLaunchPlan::Gio
        );

        let unparseable = "[Desktop Entry]\nExec=app \"unterminated\n";
        assert_eq!(
            desktop_launch_plan(unparseable, "/tmp/app.desktop"),
            DesktopLaunchPlan::Gio
        );
    }

    #[test]
    fn launch_desktop_file_spawns_non_dbus_app_directly_not_via_gio() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sleepy.desktop");
        std::fs::write(&path, "[Desktop Entry]\nName=Sleepy\nExec=/bin/sleep 30\n").unwrap();
        let mut child = launch_desktop_file(path.to_str().unwrap(), &Config::default()).unwrap();
        // The child PID must be the app itself, not a `gio launch` wrapper.
        // exec releases the spawning parent before the kernel renames the
        // task, so comm can still hold the test thread's name right after
        // spawn returns. Wait for the name to settle; a wrapper would keep
        // its own name and fail the assertion.
        let comm_path = format!("/proc/{}/comm", child.id());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let comm = loop {
            let comm = std::fs::read_to_string(&comm_path).unwrap();
            if comm.trim() == "sleep" || std::time::Instant::now() >= deadline {
                break comm;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(comm.trim(), "sleep");
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn direct_command_text_accepts_bare_command_with_arguments() {
        match direct_command("printf hello") {
            Some(DirectCommand::Argv(argv)) => {
                assert_eq!(argv, vec!["printf", "hello"]);
            }
            other => panic!("expected argv, got {other:?}"),
        }
    }

    #[test]
    fn direct_command_text_accepts_a_quoted_executable_path() {
        match direct_command(r#""/bin/echo" hello"#) {
            Some(DirectCommand::Argv(argv)) => assert_eq!(argv, vec!["/bin/echo", "hello"]),
            other => panic!("expected argv, got {other:?}"),
        }
    }

    #[test]
    fn direct_command_text_keeps_cmd_prefix_as_a_filter() {
        match direct_command(":cmd printf hello") {
            Some(DirectCommand::Argv(argv)) => assert_eq!(argv, vec!["printf", "hello"]),
            _ => panic!("expected argv from the :cmd filter"),
        }
    }

    #[test]
    fn direct_command_text_accepts_shell_prefix_as_explicit_shell() {
        match direct_command(":shell printf hello; echo done") {
            Some(DirectCommand::Shell(command)) => {
                assert_eq!(command, "printf hello; echo done")
            }
            _ => panic!("expected shell command"),
        }
    }

    #[test]
    fn direct_command_text_rejects_shell_syntax_without_the_shell_prefix() {
        for line in [
            "printf hi; touch /tmp/pwned",
            "printf hi && touch /tmp/pwned",
            "printf $(id)",
            ":cmd printf hi; touch /tmp/pwned",
        ] {
            assert!(
                direct_command(line).is_none(),
                "accepted shell syntax in implicit mode: {line:?}"
            );
        }
    }

    #[test]
    fn direct_command_text_keeps_other_prefixes_as_searches() {
        assert!(direct_command(":app printf hello").is_none());
        assert!(direct_command("unknown-command hello").is_none());
        assert!(direct_command("printf").is_none());
    }
}
