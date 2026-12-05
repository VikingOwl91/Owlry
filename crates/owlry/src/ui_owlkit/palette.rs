//! owlry's colour tokens for the owlkit client: the same `[appearance]`
//! keys the GTK client turns into `--owlry-*` CSS variables, so a user's
//! config carries over unchanged.
//!
//! The base the overrides sit on: the owl theme's colours for
//! `theme = "owl"`, the desktop's owlkit theme (Apex unless the user chose
//! another) for anything else. A custom GTK CSS theme file cannot be read
//! here; its colour tokens can.
//!
//! One token does not apply: `accent_bright`, the GTK client's text on its
//! opaque accent fill. The selected row here is a faint accent tint, and
//! its text is the theme's `text`.

use crate::config::{AppearanceConfig, ThemeColors};
use owlkit::theme::{Choice, Themes};
use owlkit::tiny_skia::Color;
use owlkit::{Flavor, Role, Variant};

/// The tokens the client draws with.
pub struct Palette {
    pub bg: Color,
    pub bg_secondary: Color,
    pub border: Color,
    pub text: Color,
    pub text_secondary: Color,
    pub accent: Color,
    /// The search field's colours, for owlkit's text field, which paints
    /// from theme roles only.
    pub field: Variant,
    colors: ThemeColors,
}

impl Palette {
    pub fn from_config(appearance: &AppearanceConfig) -> Palette {
        let base = match appearance.theme.as_deref() {
            Some("owl") => owl(),
            _ => roles(&desktop()),
        };
        Palette::over(base, &appearance.colors)
    }

    /// A variant's own colours, without a user's tokens: a tile of the
    /// themes sheet.
    #[cfg(test)]
    pub fn of(variant: &Variant) -> Palette {
        Palette::over(roles(variant), &ThemeColors::default())
    }

    /// `base`'s colours (bg, bg_secondary, border, text, text_secondary,
    /// accent) under the user's colour tokens `c`.
    fn over(base: [u32; 6], c: &ThemeColors) -> Palette {
        let pick = |token: &Option<String>, base: u32| {
            token.as_deref().and_then(parse_color).unwrap_or(rgb(base))
        };
        let mut p = Palette {
            bg: pick(&c.background, base[0]),
            bg_secondary: pick(&c.background_secondary, base[1]),
            border: pick(&c.border, base[2]),
            text: pick(&c.text, base[3]),
            text_secondary: pick(&c.text_secondary, base[4]),
            accent: pick(&c.accent, base[5]),
            field: Variant::apex(Flavor::Neon),
            colors: c.clone(),
        };
        p.field = field_variant(&p);
        p
    }

    /// A provider's badge colour: its `badge_*` token, else the GTK
    /// client's default for it.
    pub fn badge(&self, provider: &str) -> Color {
        let c = &self.colors;
        let (token, default) = match provider {
            "app" => (&c.badge_app, 0x3584e4),
            "bookmarks" => (&c.badge_bookmark, 0xf5a623),
            "calc" | "conv" => (&c.badge_calc, 0xf6d32d),
            "clipboard" => (&c.badge_clip, 0x8b5cf6),
            "cmd" => (&c.badge_cmd, 0x9141ac),
            "dmenu" => (&c.badge_dmenu, 0x33d17a),
            "emoji" | "rofimoji" => (&c.badge_emoji, 0xf472b6),
            "filesearch" => (&c.badge_file, 0x22d3ee),
            "scripts" => (&c.badge_script, 0xa3e635),
            "ssh" => (&c.badge_ssh, 0x2dd4bf),
            "power" | "sys" | "system" => (&c.badge_power, 0xef4444),
            "uuctl" => (&c.badge_uuctl, 0xff7800),
            "websearch" => (&c.badge_web, 0x2190a4),
            _ => return self.accent,
        };
        token
            .as_deref()
            .and_then(parse_color)
            .unwrap_or(rgb(default))
    }
}

/// The owl theme's colours (`resources/owl-theme.css`), in token order.
fn owl() -> [u32; 6] {
    [0x1a1b26, 0x24283b, 0x414868, 0xc0caf5, 0x565f89, 0xe0af68]
}

/// The desktop's owlkit theme as the same tokens.
///
/// ponytail: read once per open, no portal accent or high-contrast and no
/// reload; owlbar's `theme.rs` has the full resolve when it matters.
/// The desktop's owlkit theme, Apex unless the user chose another.
fn desktop() -> Variant {
    let choice = Choice::desktop().unwrap_or_default();
    let (v, error) = Themes::user().resolve_or_apex(&choice, true);
    if let Some(error) = error {
        log::warn!("owlkit theme: {error}");
    }
    v
}

/// The base colours a variant gives the palette, in [`Palette::over`]'s order.
fn roles(v: &Variant) -> [u32; 6] {
    [
        v.rgb(Role::Bg),
        v.rgb(Role::Surface),
        v.rgb(Role::Border),
        v.rgb(Role::Text),
        v.rgb(Role::Muted),
        v.rgb(Role::FocusMax),
    ]
}

/// The palette's text, muted text, accent (the caret) and a selection of
/// the accent over the field's ground, as an owlkit theme of its own: the
/// kit's text field takes colours from theme roles, never injected.
fn field_variant(p: &Palette) -> Variant {
    let hex = |c: Color| {
        let c = c.to_color_u8();
        format!("#{:02x}{:02x}{:02x}", c.red(), c.green(), c.blue())
    };
    let mix = |a: Color, b: Color, t: f32| {
        Color::from_rgba(
            a.red() + (b.red() - a.red()) * t,
            a.green() + (b.green() - a.green()) * t,
            a.blue() + (b.blue() - a.blue()) * t,
            1.0,
        )
        .unwrap_or(b)
    };
    let toml = format!(
        "name = \"owlry\"\n[variant.field]\ndark = true\ninherits = \"apex/neon\"\n\
         [variant.field.colors]\ntext = \"{}\"\nmuted = \"{}\"\n\
         focusActive = \"{}\"\nfocusMarked = \"{}\"\n",
        hex(p.text),
        hex(p.text_secondary),
        hex(p.accent),
        hex(mix(p.bg_secondary, p.accent, 0.35)),
    );
    let mut themes = Themes::from_dirs(std::iter::empty::<&std::path::Path>());
    match themes
        .load_str("owlry", &toml)
        .and_then(|name| themes.variant(&format!("{name}/field")))
    {
        Ok(v) => v,
        Err(e) => {
            log::warn!("owlkit field theme: {e}");
            Variant::apex(Flavor::Neon)
        }
    }
}

fn rgb(v: u32) -> Color {
    Color::from_rgba8((v >> 16) as u8, (v >> 8) as u8, v as u8, 255)
}

/// A CSS colour as the config writes them: `#rgb`, `#rrggbb`, `#rrggbbaa`,
/// `rgb(r, g, b)` or `rgba(r, g, b, a)`. None for anything else (named
/// colours, `@define-color` references).
pub fn parse_color(s: &str) -> Option<Color> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix('#') {
        let n = |i: usize, w: usize| u8::from_str_radix(hex.get(i..i + w)?, 16).ok();
        return match hex.len() {
            3 => Some(Color::from_rgba8(
                n(0, 1)? * 17,
                n(1, 1)? * 17,
                n(2, 1)? * 17,
                255,
            )),
            6 => Some(Color::from_rgba8(n(0, 2)?, n(2, 2)?, n(4, 2)?, 255)),
            8 => Some(Color::from_rgba8(n(0, 2)?, n(2, 2)?, n(4, 2)?, n(6, 2)?)),
            _ => None,
        };
    }
    let args = s
        .strip_prefix("rgba(")
        .or_else(|| s.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<&str> = args.split(',').map(str::trim).collect();
    let byte = |p: &str| p.parse::<f32>().ok().map(|v| v.clamp(0.0, 255.0) as u8);
    let alpha = match parts.get(3) {
        Some(a) => (a.parse::<f32>().ok()?.clamp(0.0, 1.0) * 255.0).round() as u8,
        None if parts.len() == 3 => 255,
        None => return None,
    };
    Some(Color::from_rgba8(
        byte(parts.first()?)?,
        byte(parts.get(1)?)?,
        byte(parts.get(2)?)?,
        alpha,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_colours_parse() {
        let rgba = |c: Color| c.to_color_u8();
        let c = |s| {
            parse_color(s)
                .map(rgba)
                .map(|c| (c.red(), c.green(), c.blue(), c.alpha()))
        };
        assert_eq!(c("#e0af68"), Some((0xe0, 0xaf, 0x68, 255)));
        assert_eq!(c("#fff"), Some((255, 255, 255, 255)));
        assert_eq!(c("#00000080"), Some((0, 0, 0, 0x80)));
        assert_eq!(c("rgb(26, 27, 38)"), Some((26, 27, 38, 255)));
        assert_eq!(c("rgba(26,27,38,0.5)"), Some((26, 27, 38, 128)));
        assert_eq!(c("red"), None);
        assert_eq!(c("#12"), None);
        assert_eq!(c("rgba(1,2)"), None);
    }
}
