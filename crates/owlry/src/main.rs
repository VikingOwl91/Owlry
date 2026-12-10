use log::{info, warn};
use std::os::unix::io::AsRawFd;

use owlry::cli::{CliArgs, Command};
use owlry::{client, commands, paths};

#[cfg(feature = "dev-logging")]
use log::debug;

/// Try to acquire an exclusive lock on the UI lock file.
///
/// Returns `Some(File)` if the lock was acquired (no other instance running),
/// or `None` if another instance already holds the lock.
/// The returned `File` must be kept alive for the duration of the process.
fn try_acquire_lock() -> std::io::Result<Option<std::fs::File>> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    let socket_path = paths::socket_path()?;
    let lock_path = socket_path.with_file_name("owlry-ui.lock");

    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&lock_path)?;
    // The lock file has no content; only the flock matters. Do not truncate an
    // existing path, and refuse anything that is not our own regular file (for
    // example a hardlink planted in a shared runtime directory). Once the
    // descriptor is validated, tighten the mode through that descriptor.
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } || metadata.nlink() != 1
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("unsafe UI lock file '{}'", lock_path.display()),
        ));
    }
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    let fd = file.as_raw_fd();
    let ret = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
    if ret == 0 {
        return Ok(Some(file));
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(error)
    }
}

fn main() {
    // Capture process-start as early as possible so the UI can measure the
    // pre-activate GTK/display/D-Bus init cost (see app::on_activate timing).
    let _ = owlry::ui::BOOT.set(std::time::Instant::now());

    let args = CliArgs::parse_args();

    // Subcommand dispatch. Each commands::* function calls std::process::exit
    // and never returns. Daemon mode also installs env_logger; the other
    // subcommands stay quiet by default.
    if args.daemon {
        init_logger();
        commands::run_daemon();
    }

    match args.command.clone() {
        Some(Command::Daemon) => {
            init_logger();
            commands::run_daemon();
        }
        Some(Command::Doctor) => commands::run_doctor(),
        Some(Command::Providers { id }) => commands::run_providers(id),
        Some(Command::Refresh { id }) => commands::run_refresh(id),
        Some(Command::Config { action }) => commands::run_config(action),
        Some(Command::MigrateConfig { force }) => commands::run_migrate_config(force),
        Some(Command::Dmenu { prompt }) => {
            init_logger();
            commands::run_dmenu(prompt);
        }
        Some(Command::Selector { prompt }) => {
            init_logger();
            commands::run_selector(prompt);
        }
        None => {
            // Fall through to UI launch below.
        }
    }

    // Default: launch the UI.
    init_logger();

    #[cfg(feature = "dev-logging")]
    {
        debug!("┌─────────────────────────────────────────┐");
        debug!("│  DEV-LOGGING: Verbose output enabled    │");
        debug!("└─────────────────────────────────────────┘");
        debug!("CLI args: {:?}", args);
    }

    // Toggle behavior: if another instance is already running, tell the daemon
    // to toggle visibility and exit immediately.
    let _lock_guard = match try_acquire_lock() {
        Ok(Some(file)) => file,
        Ok(None) => {
            info!("Another owlry instance detected, sending toggle");
            let socket_path = match client::CoreClient::socket_path() {
                Ok(path) => path,
                Err(e) => {
                    eprintln!("Cannot resolve the owlry socket path: {e}");
                    std::process::exit(1);
                }
            };
            if let Ok(mut client) = client::CoreClient::connect(&socket_path) {
                if let Err(e) = client.toggle() {
                    eprintln!("Failed to toggle existing instance: {}", e);
                    std::process::exit(1);
                }
            } else {
                eprintln!("Another instance is running but daemon is unreachable");
                std::process::exit(1);
            }
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("Cannot start owlry: {e}");
            std::process::exit(1);
        }
    };

    info!("Starting Owlry launcher");

    // Diagnostic: log critical environment variables.
    let home = std::env::var("HOME").unwrap_or_else(|_| "<not set>".to_string());
    let path = std::env::var("PATH").unwrap_or_else(|_| "<not set>".to_string());
    let xdg_data = std::env::var("XDG_DATA_HOME").unwrap_or_else(|_| "<not set>".to_string());
    info!("HOME={}", home);
    info!("PATH={}", path);
    info!("XDG_DATA_HOME={}", xdg_data);

    if home == "<not set>" || path == "<not set>" {
        warn!("Critical environment variables missing! Items may not load correctly.");
    }

    std::process::exit(owlry::ui::run(args));
}

fn init_logger() {
    let _ = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or(default_log_filter()),
    )
    .format_timestamp_millis()
    .try_init();
}

/// The filter when `RUST_LOG` is unset. zbus traces its D-Bus handshake at
/// info, and once a dependency turns on tracing's `log` feature (calloop does,
/// in owlkit-ui builds) that reaches this logger, so every launch moved into a
/// scope would print it.
fn default_log_filter() -> String {
    let level = if cfg!(feature = "dev-logging") {
        "debug"
    } else {
        "info"
    };
    format!("{level},zbus=warn,tracing=warn")
}

#[cfg(test)]
mod tests {
    use log::{Level, Log, Metadata};

    #[test]
    fn the_default_filter_keeps_owlry_and_quiets_zbus() {
        let logger = env_logger::Builder::new()
            .parse_filters(&super::default_log_filter())
            .build();
        let shown = |target, level| {
            logger.enabled(&Metadata::builder().target(target).level(level).build())
        };
        assert!(shown("owlry::launch", Level::Info));
        assert!(!shown("zbus::connection::handshake::common", Level::Info));
        assert!(!shown("tracing::span", Level::Info));
        assert!(shown("zbus::connection", Level::Warn));
    }
}
