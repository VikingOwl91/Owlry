pub mod actions;
pub mod highlight;
pub mod icon;
pub mod labels;
#[cfg(feature = "gtk-ui")]
mod main_window;
pub mod provider_meta;
#[cfg(feature = "gtk-ui")]
mod result_row;
pub mod submenu;

#[cfg(feature = "gtk-ui")]
pub use main_window::MainWindow;
#[cfg(feature = "gtk-ui")]
pub use result_row::ResultRow;

use crate::cli::CliArgs;

/// Process-start timestamp, set once at the top of `main()`. Lets a client
/// measure the init cost before its first log line. Enable with RUST_LOG=debug.
pub static BOOT: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Runs this build's UI until its window closes, and returns the exit code.
/// GTK unless built without `gtk-ui`, or `OWLRY_UI=owlkit` picks the owlkit
/// client in a build with both.
pub fn run(args: CliArgs) -> i32 {
    #[cfg(feature = "owlkit-ui")]
    if !cfg!(feature = "gtk-ui") || std::env::var("OWLRY_UI").is_ok_and(|v| v == "owlkit") {
        return crate::ui_owlkit::run(args);
    }
    #[cfg(feature = "gtk-ui")]
    {
        crate::app::OwlryApp::new(args).run()
    }
    #[cfg(not(feature = "gtk-ui"))]
    {
        let _ = args;
        eprintln!("owlry: this build has no UI (built without the gtk-ui feature)");
        1
    }
}
