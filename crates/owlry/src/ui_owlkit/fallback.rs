//! Fonts for the characters owlkit's own cannot draw.
//!
//! owlkit reads a short list of font files instead of every installed one,
//! which keeps the cold start short and leaves any script outside that list
//! (Kannada in a kaomoji, CJK in a file name) as empty boxes. Here a
//! character that comes out without a glyph is looked up in fontconfig, and
//! the font that covers it is loaded: one `fc-match` (about 20 ms) for each
//! text that needs one, once per run.
//!
//! A stopgap until owlkit does this itself (Owlibou/owlkit#1).

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Command;

use owlkit::cosmic_text::{FontSystem, fontdb};
use owlkit::text::{self, Style};

/// How many fonts one text may bring in: one per script it mixes.
const ROUNDS: usize = 4;

/// The characters already looked at, and the font files already loaded.
#[derive(Default)]
pub struct Fallback {
    /// Looked at once: drawn by a loaded font, covered by one loaded since,
    /// or in no installed font at all.
    asked: HashSet<char>,
    /// The files in the database, read from it at the first lookup.
    files: Option<HashSet<PathBuf>>,
}

impl Fallback {
    /// Loads the fonts `text` needs and `fonts` lacks. Call it before `text`
    /// is shaped for drawing, so no line is kept with empty boxes in it.
    /// A text of characters seen before costs a scan and nothing else.
    pub fn cover(&mut self, fonts: &mut FontSystem, family: &str, text: &str) {
        let new: Vec<char> = text
            .chars()
            .filter(|c| !c.is_ascii() && !self.asked.contains(c))
            .collect();
        if new.is_empty() {
            return;
        }
        self.asked.extend(&new);
        for _ in 0..ROUNDS {
            let mut missing = undrawn(fonts, family, text);
            missing.retain(|c| new.contains(c));
            if missing.is_empty() {
                return;
            }
            let Some(file) = font_for(&missing) else {
                return;
            };
            let files = self.files.get_or_insert_with(|| loaded(fonts.db()));
            // fontconfig has nothing better than what is loaded already.
            if !files.insert(file.clone()) {
                return;
            }
            if let Err(e) = fonts.db_mut().load_font_file(&file) {
                log::warn!("fonts: cannot read {}: {e}", file.display());
                return;
            }
            log::info!(
                "fonts: loaded {} for {}",
                file.display(),
                missing
                    .iter()
                    .map(|c| code_point(*c))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
        }
    }
}

/// The characters of `text` that shape to no glyph, each once.
fn undrawn(fonts: &mut FontSystem, family: &str, text: &str) -> Vec<char> {
    let buffer = text::shape(fonts, family, text, Style::plain(16.0), f32::MAX);
    let mut missing = Vec::new();
    for run in buffer.layout_runs() {
        for glyph in run.glyphs.iter().filter(|g| g.glyph_id == 0) {
            for c in run.text.get(glyph.start..glyph.end).unwrap_or("").chars() {
                if !missing.contains(&c) {
                    missing.push(c);
                }
            }
        }
    }
    missing
}

/// The font file fontconfig likes best for `chars`, if `fc-match` runs.
fn font_for(chars: &[char]) -> Option<PathBuf> {
    let charset: Vec<String> = chars.iter().map(|c| format!("{:x}", *c as u32)).collect();
    let out = Command::new("fc-match")
        .args(["--format", "%{file}"])
        .arg(format!(":charset={}", charset.join(" ")))
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    let file = String::from_utf8(out.stdout).ok()?;
    (!file.is_empty()).then(|| PathBuf::from(file))
}

/// The font files in `db`.
fn loaded(db: &fontdb::Database) -> HashSet<PathBuf> {
    db.faces()
        .filter_map(|face| match &face.source {
            fontdb::Source::File(path) => Some(path.clone()),
            _ => None,
        })
        .collect()
}

fn code_point(c: char) -> String {
    format!("U+{:04X}", c as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether fontconfig knows a font with `c` that owlkit did not load.
    fn installed_only(fonts: &FontSystem, c: char) -> bool {
        font_for(&[c]).is_some_and(|file| {
            let covers = Command::new("fc-list")
                .arg(format!(":charset={:x}", c as u32))
                .arg("file")
                .output()
                .is_ok_and(|out| !out.stdout.is_empty());
            covers && !loaded(fonts.db()).contains(&file)
        })
    }

    #[test]
    fn a_character_outside_owlkits_fonts_gets_its_font() {
        let mut fonts = owlkit::fonts::load_with(None, &["Bold"]);
        // Kannada (the kaomoji ಠ_ಠ) and katakana (ツ): two scripts, two fonts.
        let wanted: Vec<char> = ['ಠ', 'ツ']
            .into_iter()
            .filter(|c| installed_only(&fonts.system, *c))
            .collect();
        if wanted.is_empty() {
            eprintln!("no font here that owlkit does not load; nothing to check");
            return;
        }
        let text: String = wanted.iter().flat_map(|c| [*c, '_']).collect();
        assert_eq!(
            undrawn(&mut fonts.system, &fonts.family, &text),
            wanted,
            "owlkit's own fonts draw none of them"
        );

        let mut fallback = Fallback::default();
        fallback.cover(&mut fonts.system, &fonts.family, &text);
        assert!(undrawn(&mut fonts.system, &fonts.family, &text).is_empty());

        // Seen before: nothing is asked again, nothing more is loaded.
        let faces = fonts.system.db().len();
        fallback.cover(&mut fonts.system, &fonts.family, &text);
        assert_eq!(fonts.system.db().len(), faces);
    }

    #[test]
    fn plain_text_asks_for_nothing() {
        let mut fonts = owlkit::fonts::load_with(None, &["Bold"]);
        let faces = fonts.system.db().len();
        let mut fallback = Fallback::default();
        fallback.cover(&mut fonts.system, &fonts.family, "Firefox 1.0 (web)");
        assert_eq!(fonts.system.db().len(), faces);
        assert!(fallback.asked.is_empty() && fallback.files.is_none());
    }
}
