//! The owlkit client: the launcher window drawn with owlkit on a bare
//! wlr-layer-shell surface instead of GTK. Experimental (feature
//! `owlkit-ui`); it talks to the same daemon over the same socket and
//! launches through the same code (`crate::launch`) as the GTK client.
//!
//! Not here yet, against the GTK client: IME, AT-SPI, custom GTK CSS themes
//! (only the `[appearance]` colour tokens apply), pointer input, lazy paging
//! past `max_results`, and the selector protocol mode.

mod draw;
mod model;
mod palette;
mod window;

use crate::cli::CliArgs;
use crate::config::Config;

/// Opens the window and runs it until it closes; the process's exit code.
pub fn run(args: CliArgs) -> i32 {
    let config = Config::load_or_default();
    // The icon theme from the GTK settings files, as GTK reads it; no
    // gsettings spawn on the way to the first frame.
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".config")))
        .unwrap_or_default();
    let (mut theme, source) = owlkit::icons::detect(None, None, &config_home);
    if source == "default" {
        // GTK's own fallback: Adwaita carries the symbolic icons owlry asks for.
        theme = "Adwaita".into();
    }
    log::info!("icon theme {theme} (from {source})");
    let icons = owlkit::icons::Icons::new(owlkit::icons::Dirs::from_env(), &theme);
    let painter = draw::Painter::load(icons);
    let model = model::Model::new(&args, config);
    match window::run(model, painter) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("owlry: {e}");
            1
        }
    }
}
