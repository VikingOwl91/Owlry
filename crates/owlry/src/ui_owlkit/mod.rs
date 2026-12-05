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
#[cfg(test)]
mod sheet;
mod window;

use crate::cli::CliArgs;
use crate::config::Config;

/// Opens the window and runs it until it closes; the process's exit code.
pub fn run(args: CliArgs) -> i32 {
    let config = Config::load_or_default();
    // The icon theme as the other owl apps find it: gsettings, then GTK's
    // settings.ini.
    let (mut icons, found) = owlkit::icons::resolve(None);
    if found.source == "default" {
        // GTK's own fallback: Adwaita carries the symbolic icons owlry asks for.
        icons = owlkit::icons::Icons::new(owlkit::icons::Dirs::from_env(), "Adwaita");
        log::info!("icon theme Adwaita (none set)");
    } else {
        log::info!("icon theme {} (from {})", found.name, found.source);
    }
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
