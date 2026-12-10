//! `docs/themes.png`: the client in every theme variant owlkit ships, as
//! owlkit's sheet lays it out. `just themes` draws it after a change to the
//! client's look or to owlkit's themes; it is not committed (it would double
//! the source tarball). Fonts and icons are the ones
//! of the machine that draws it.

use std::path::Path;

use super::draw::{self, Painter};
use super::model::Model;
use super::palette::Palette;
use crate::providers::{ItemActivation, ItemSource, LaunchItem, ProviderType};

/// A tile: the launcher window at scale 1.
const TILE: (u32, u32) = (600, 440);

/// What every tile shows: "te" typed, four results, the first selected, the
/// applications with tags as their desktop entries give them.
fn results() -> Vec<LaunchItem> {
    let item =
        |name: &str, description: &str, icon: Option<&str>, provider, tags: &[&str]| LaunchItem {
            id: name.to_lowercase(),
            name: name.into(),
            description: Some(description.into()),
            icon: icon.map(Into::into),
            provider,
            command: String::new(),
            terminal: false,
            activation: ItemActivation::Launch,
            tags: tags.iter().map(|t| t.to_string()).collect(),
            source: ItemSource::Core,
        };
    vec![
        item(
            "Terminal",
            "Use the command line",
            Some("utilities-terminal"),
            ProviderType::Application,
            &["system", "terminalemulator"],
        ),
        item(
            "Text Editor",
            "Edit text files",
            Some("accessories-text-editor"),
            ProviderType::Application,
            &["utility", "texteditor"],
        ),
        item(
            "System Monitor",
            "View current processes and monitor system state",
            Some("utilities-system-monitor"),
            ProviderType::Application,
            &["system", "monitor", "gtk"],
        ),
        item("tee", "Run tee", None, ProviderType::Command, &[]),
    ]
}

#[test]
#[ignore = "writes docs/themes.png; `just themes` runs it"]
fn themes_sheet() {
    let icons = owlkit::icons::Icons::new(owlkit::icons::Dirs::from_env(), "Adwaita");
    let mut painter = Painter::load(icons);
    let size = (TILE.0 as f32, TILE.1 as f32);
    let sheet = owlkit::sheet::draw(TILE, |variant, canvas| {
        let mut model = Model::sample(Palette::of(variant), "te", results());
        draw::frame(canvas, &mut painter, &mut model, 1.0, size, true);
        Ok(())
    })
    .expect("the sheet");
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/themes.png");
    sheet.save_png(&path).expect("docs/themes.png");
}
