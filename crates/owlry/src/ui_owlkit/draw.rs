//! One frame of the launcher, painted on the CPU into the surface's buffer:
//! the panel, the mode and the tabs, the search field, the rows in view and
//! the hints. Sizes are the GTK client's (`resources/base.css`), in logical
//! pixels times the scale `s`.

use owlkit::Rect;
use owlkit::canvas::Canvas;
use owlkit::cosmic_text::SwashCache;
use owlkit::icons::Icons;
use owlkit::kit::{self, Fonts, Input, Memory, Ui};
use owlkit::text::{self, Align, Line, Lines, Public, Style, Text};
use owlkit::tiny_skia::{
    Color, FillRule, FilterQuality, Paint, PathBuilder, PixmapPaint, Stroke, Transform,
};

use super::model::{Model, Part};
use crate::providers::{LaunchItem, ProviderType};
use crate::ui::labels;

/// Around the panel, and inside it (`.owlry-main`).
const MARGIN: f32 = 16.0;
const PAD: f32 = 12.0;
/// Between the panel's parts.
const GAP: f32 = 8.0;
/// The header's height (mode pill and tab pills).
const HEADER: f32 = 28.0;
/// The search field's height (`.owlry-search`: 24 + 2 × 12 padding + 2 × 2 border).
const FIELD: f32 = 52.0;
/// Text lines are this times their size tall, as owlkit shapes them.
const LINE: f32 = 1.3;
/// A result row's height, and its icon's size.
pub const ROW: f32 = 60.0;
const ICON: f32 = 32.0;
/// The hints line's height.
const HINTS: f32 = 24.0;

/// The fonts, the lines kept between frames, the icon theme, and what
/// owlkit's text field keeps between frames (its focus).
pub struct Painter {
    pub fonts: Fonts,
    pub lines: Lines,
    pub icons: Icons,
    /// The field is focused for good; the keys reach it through the model,
    /// never through a frame's input, which stays empty.
    mem: Memory,
    input: Input,
}

/// The search field's id in the kit.
const FIELD_ID: kit::Id = 1;

impl Painter {
    pub fn load(icons: Icons) -> Painter {
        let fonts = owlkit::fonts::load_with(None, &["Bold"]);
        for note in &fonts.notes {
            log::info!("owlkit {note}");
        }
        Painter {
            fonts: Fonts {
                system: fonts.system,
                family: fonts.family,
                glyphs: SwashCache::new(),
            },
            // The rows in view, their descriptions and badges, the tabs:
            // a few dozen lines a frame.
            lines: Lines::default(),
            icons,
            mem: Memory::default(),
            input: Input::default(),
        }
    }

    /// Draws one line of `t` in the box `r`, centred on its height.
    #[allow(clippy::too_many_arguments)]
    fn text(
        &mut self,
        p: &mut Canvas<'_>,
        t: Text<'_>,
        r: Rect,
        style: Style,
        c: Color,
        align: Align,
    ) {
        let family = &self.fonts.family;
        let fonts = &mut self.fonts.system;
        let mut once;
        let buffer = match t {
            Text::Kept(public) => self.lines.get(public, style, r.width, || {
                text::shape(fonts, family, public.as_str(), style, r.width)
            }),
            Text::Once(s) => {
                once = text::shape(fonts, family, s, style, r.width);
                &mut once
            }
        };
        let line = Line {
            text: t,
            x: r.x,
            y: r.y,
            style,
            color: c,
            max_width: r.width,
            align,
        };
        let baseline = (r.height - style.size * LINE) / 2.0 + style.size;
        text::stamp(fonts, &mut self.fonts.glyphs, p, buffer, &line, baseline);
    }

    /// How wide `t` sets in `style`.
    fn width(&mut self, t: &str, style: Style) -> f32 {
        let family = &self.fonts.family;
        let fonts = &mut self.fonts.system;
        text::width(self.lines.get(Public::shown(t), style, f32::MAX, || {
            text::shape(fonts, family, t, style, f32::MAX)
        }))
    }
}

/// How many rows fit in a surface `h` logical pixels tall.
pub fn rows_in_view(h: f32) -> usize {
    let list = h - 2.0 * (MARGIN + PAD) - HEADER - FIELD - HINTS - 4.0 * GAP;
    (list / ROW).floor().max(1.0) as usize
}

/// Where the frame's parts sit, in buffer pixels.
pub struct Layout {
    pub panel: Rect,
    pub header: Rect,
    pub field: Rect,
    /// The rows in view.
    pub list: Rect,
    pub hints: Rect,
    /// How many rows fit.
    pub rows: usize,
}

/// A stroke or an antialiased edge reaches this far (times the scale) past
/// a part's box.
pub const REACH: f32 = 2.0;

impl Layout {
    /// The layout of a frame `(w, h)` buffer pixels at scale `s`.
    pub fn of(s: f32, (w, h): (f32, f32)) -> Layout {
        // A surface smaller than its margins (a tiny configured size) gets
        // empty boxes, never negative ones.
        let panel = Rect {
            x: MARGIN * s,
            y: MARGIN * s,
            width: (w - 2.0 * MARGIN * s).max(0.0),
            height: (h - 2.0 * MARGIN * s).max(0.0),
        };
        let (x, width) = (panel.x + PAD * s, (panel.width - 2.0 * PAD * s).max(0.0));
        let header = Rect {
            x,
            y: panel.y + PAD * s,
            width,
            height: HEADER * s,
        };
        let field = Rect {
            x,
            y: header.y + HEADER * s + 2.0 * GAP * s,
            width,
            height: FIELD * s,
        };
        let rows = rows_in_view(h / s);
        let list = Rect {
            x,
            y: field.y + FIELD * s + GAP * s,
            width,
            height: rows as f32 * ROW * s,
        };
        let hints = Rect {
            x,
            y: panel.y + panel.height - PAD * s - HINTS * s,
            width,
            height: HINTS * s,
        };
        Layout {
            panel,
            header,
            field,
            list,
            hints,
            rows,
        }
    }

    /// The rows above the first and from the last that a panel corner with
    /// `radius` (and its antialiased edge) reaches into; every row between
    /// is the same row of panel.
    pub fn corner_rows(&self, radius: f32, s: f32, h: u32) -> (u32, u32) {
        let corner = radius + REACH * s;
        let top = ((self.panel.y + corner).ceil().max(0.0) as u32).min(h);
        let bottom = ((self.panel.y + self.panel.height - corner).floor().max(0.0) as u32).min(h);
        (top, bottom.max(top))
    }

    pub fn of_part(&self, part: Part) -> Rect {
        match part {
            Part::Header => self.header,
            Part::Field => self.field,
            Part::List => self.list,
            Part::Hints => self.hints,
        }
    }
}

/// The empty panel of a frame `(w, h)` buffer pixels at scale `s`: its
/// translucent fill and its edge.
pub fn panel(p: &mut Canvas<'_>, m: &Model, s: f32, (w, h): (f32, f32)) {
    let pal = &m.palette;
    let radius = m.config.appearance.border_radius as f32 * s;
    let l = Layout::of(s, (w, h));
    panel_shape(
        p,
        l.panel,
        radius,
        with_alpha(pal.bg, 0.95),
        (with_alpha(pal.border, 0.6), s),
    );
}

/// The panel's rounded box, filled and edged.
pub(super) fn panel_shape(
    p: &mut Canvas<'_>,
    r: Rect,
    radius: f32,
    fill: Color,
    edge: (Color, f32),
) {
    rounded(p, r, radius, fill, Some(edge));
}

/// Paints the frame `(w, h)` buffer pixels at scale `s`, as far as the
/// canvas reaches: a canvas over a band of the frame repaints that band.
/// Without `with_panel`, the canvas already holds the empty panel.
pub fn frame(
    p: &mut Canvas<'_>,
    painter: &mut Painter,
    m: &mut Model,
    s: f32,
    (w, h): (f32, f32),
    with_panel: bool,
) {
    if with_panel {
        panel(p, m, s, (w, h));
    }
    let pal = &m.palette;
    let (bg2, text_c, text2, accent, bright) = (
        pal.bg_secondary,
        pal.text,
        pal.text_secondary,
        pal.accent,
        pal.accent_bright,
    );
    let radius = m.config.appearance.border_radius as f32 * s;
    let font = m.config.appearance.font_size as f32;

    let l = Layout::of(s, (w, h));
    let reach = REACH * s;
    let (x, inner_w) = (l.header.x, l.header.width);

    // The tabs, right; the mode pill, left, in the room they leave.
    if p.near(l.header, reach) {
        let y = l.header.y;
        let tab_style = Style::plain((font - 3.0) * s);
        let mut tx = x + inner_w;
        for (i, ptype) in m.tab_order.iter().enumerate().rev() {
            let meta = labels::meta(ptype, &m.descs);
            let label = labels::tab_label(i, &meta);
            let tw = painter.width(&label, tab_style) + 20.0 * s;
            tx -= tw;
            let r = Rect {
                x: tx,
                y: y + 2.0 * s,
                width: tw,
                height: (HEADER - 4.0) * s,
            };
            let on = m.filter.is_enabled(ptype.clone());
            let badge = pal.badge(&ptype.to_string());
            rounded(
                p,
                r,
                6.0 * s,
                if on {
                    with_alpha(badge, 0.25)
                } else {
                    with_alpha(bg2, 0.6)
                },
                None,
            );
            let c = if on { badge } else { text2 };
            painter.text(
                p,
                Text::Kept(Public::shown(&label)),
                r,
                tab_style,
                c,
                Align::Center,
            );
            tx -= 4.0 * s;
        }
        let mode_style = Style::plain((font - 2.0) * s);
        // A pixel of slack: shaped to its own width exactly, a line can round
        // over and end in an ellipsis. At most the room the tabs leave, so a
        // long submenu title ends in an ellipsis instead of running under them.
        let mode_w =
            (painter.width(&m.mode, mode_style).ceil() + 1.0 + 24.0 * s).min((tx - x).max(0.0));
        let mode_r = Rect {
            x,
            y,
            width: mode_w,
            height: HEADER * s,
        };
        rounded(p, mode_r, 6.0 * s, with_alpha(accent, 0.15), None);
        painter.text(
            p,
            Text::Once(&m.mode),
            inset(mode_r, 12.0 * s),
            mode_style,
            accent,
            Align::Left,
        );
    }

    // The search field, focused.
    let field = l.field;
    if p.near(field, reach) {
        rounded(
            p,
            field,
            radius - 4.0 * s,
            with_alpha(bg2, 0.8),
            Some((accent, 2.0 * s)),
        );
        let text_r = Rect {
            x: field.x + 16.0 * s,
            width: field.width - 32.0 * s,
            ..field
        };
        // Focused from the first frame, never by a key, so no ring shows.
        painter.mem.focus.set(FIELD_ID);
        let mut ui = Ui::new(
            p,
            &mut painter.fonts,
            &pal.field,
            s,
            &painter.input,
            &mut painter.mem,
        );
        ui.text_field(FIELD_ID, text_r, &mut m.edit, &m.placeholder, font);
        ui.finish();
    }

    // The rows in view.
    m.keep_selected_in_view(l.rows);
    for (i, item) in m.results.iter().enumerate().skip(m.top).take(l.rows) {
        let r = Rect {
            x,
            y: l.list.y + (i - m.top) as f32 * ROW * s,
            width: inner_w,
            height: ROW * s,
        };
        if !p.near(r, reach) {
            continue;
        }
        let selected = i == m.selected;
        if selected {
            rounded(p, r, radius - 4.0 * s, with_alpha(accent, 0.18), None);
        }
        row(
            p,
            painter,
            &m.palette,
            item,
            r,
            s,
            font,
            selected,
            (text_c, text2, bright),
        );
    }

    // The hints, along the bottom.
    if p.near(l.hints, reach) {
        painter.text(
            p,
            Text::Kept(Public::shown(&m.hints)),
            l.hints,
            Style::plain((font - 2.0) * s),
            text2,
            Align::Center,
        );
    }
}

/// One result: its icon, its name over its description, its provider badge.
#[allow(clippy::too_many_arguments)]
fn row(
    p: &mut Canvas<'_>,
    painter: &mut Painter,
    pal: &super::palette::Palette,
    item: &LaunchItem,
    r: Rect,
    s: f32,
    font: f32,
    selected: bool,
    (text_c, text2, bright): (Color, Color, Color),
) {
    let pad = 12.0 * s;
    let icon = ICON * s;
    let ix = r.x + pad;
    let iy = r.y + (r.height - icon) / 2.0;
    icon_of(
        p,
        painter,
        item,
        Rect {
            x: ix,
            y: iy,
            width: icon,
            height: icon,
        },
        s,
        text_c,
    );

    let provider = item.provider.to_string();
    let badge_style = Style {
        size: (font - 4.0) * s,
        weight: 600,
        spacing: 0.5 * s,
    };
    let badge_text = provider.to_uppercase();
    let bw = painter.width(&badge_text, badge_style) + 16.0 * s;
    let badge_r = Rect {
        x: r.x + r.width - pad - bw,
        y: r.y + (r.height - 20.0 * s) / 2.0,
        width: bw,
        height: 20.0 * s,
    };
    let bc = pal.badge(&provider);
    rounded(p, badge_r, 6.0 * s, with_alpha(bc, 0.2), None);
    painter.text(
        p,
        Text::Kept(Public::shown(&badge_text)),
        badge_r,
        badge_style,
        bc,
        Align::Center,
    );

    let tx = ix + icon + pad;
    let tw = (badge_r.x - pad - tx).max(1.0);
    let name_c = if selected { bright } else { text_c };
    let desc_c = if selected { bright } else { text2 };
    let name_style = Style {
        size: font * s,
        weight: 500,
        spacing: 0.0,
    };
    let name_h = font * s * 1.5;
    match &item.description {
        Some(desc) => {
            let desc_style = Style::plain((font - 2.0) * s);
            let desc_h = (font - 2.0) * s * 1.5;
            let top = r.y + (r.height - name_h - desc_h) / 2.0;
            let nr = Rect {
                x: tx,
                y: top,
                width: tw,
                height: name_h,
            };
            painter.text(
                p,
                Text::Kept(Public::shown(&item.name)),
                nr,
                name_style,
                name_c,
                Align::Left,
            );
            let dr = Rect {
                x: tx,
                y: top + name_h,
                width: tw,
                height: desc_h,
            };
            painter.text(
                p,
                Text::Kept(Public::shown(desc)),
                dr,
                desc_style,
                desc_c,
                Align::Left,
            );
        }
        None => {
            let nr = Rect {
                x: tx,
                y: r.y,
                width: tw,
                height: r.height,
            };
            painter.text(
                p,
                Text::Kept(Public::shown(&item.name)),
                nr,
                name_style,
                name_c,
                Align::Left,
            );
        }
    }
}

/// The row's icon, as the GTK row picks it: `text:` and emoji as text, a
/// path as a file, a name from the icon theme, else the provider's default.
fn icon_of(
    p: &mut Canvas<'_>,
    painter: &mut Painter,
    item: &LaunchItem,
    r: Rect,
    s: f32,
    c: Color,
) {
    let name = match item.icon.as_deref() {
        Some(t) if t.starts_with("text:") || !t.starts_with(|ch: char| ch.is_ascii()) => {
            let t = t.strip_prefix("text:").unwrap_or(t);
            painter.text(
                p,
                Text::Kept(Public::shown(t)),
                r,
                Style::plain(24.0 * s),
                c,
                Align::Center,
            );
            return;
        }
        // Bundled GTK resources (`/org/owlry/...`) are not files.
        Some(t) if t.starts_with("/org/owlry/") => default_icon(&item.provider),
        Some(t) => t,
        None => default_icon(&item.provider),
    };
    let px = r.width.round() as u32;
    let Some(pixmap) = painter.icons.get(name, px) else {
        return;
    };
    p.pixmap.draw_pixmap(
        r.x as i32 - p.x,
        r.y as i32 - p.y,
        pixmap.as_ref(),
        &PixmapPaint {
            quality: FilterQuality::Bilinear,
            ..PixmapPaint::default()
        },
        Transform::identity(),
        None,
    );
}

fn default_icon(provider: &ProviderType) -> &'static str {
    match provider {
        ProviderType::Application => "application-x-executable-symbolic",
        ProviderType::Command => "utilities-terminal-symbolic",
        ProviderType::Dmenu => "view-list-symbolic",
        ProviderType::Plugin(_) => "application-x-addon-symbolic",
    }
}

fn with_alpha(c: Color, a: f32) -> Color {
    let mut c = c;
    c.apply_opacity(a);
    c
}

fn inset(r: Rect, dx: f32) -> Rect {
    Rect {
        x: r.x + dx,
        width: (r.width - 2.0 * dx).max(1.0),
        ..r
    }
}

/// Fills `r` with corners of radius `rad`, and strokes its edge if asked.
fn rounded(p: &mut Canvas<'_>, r: Rect, rad: f32, c: Color, edge: Option<(Color, f32)>) {
    // `clamp` panics when its upper bound is below the lower one.
    let rad = rad.clamp(0.0, (r.width.min(r.height) / 2.0).max(0.0));
    // The path in frame coordinates, moved into the window by the
    // transform: built in the window's own numbers, its curves would round
    // differently in a band than in the whole frame, and a repainted band
    // would not meet the pixels around it.
    let (x0, y0) = (r.x, r.y);
    let (x1, y1) = (x0 + r.width, y0 + r.height);
    let window = Transform::from_translate(-p.x as f32, -p.y as f32);
    // A quarter circle as one cubic: the control points sit this far along.
    let k = rad * 0.552_284_8;
    let mut b = PathBuilder::new();
    b.move_to(x0 + rad, y0);
    b.line_to(x1 - rad, y0);
    b.cubic_to(x1 - rad + k, y0, x1, y0 + rad - k, x1, y0 + rad);
    b.line_to(x1, y1 - rad);
    b.cubic_to(x1, y1 - rad + k, x1 - rad + k, y1, x1 - rad, y1);
    b.line_to(x0 + rad, y1);
    b.cubic_to(x0 + rad - k, y1, x0, y1 - rad + k, x0, y1 - rad);
    b.line_to(x0, y0 + rad);
    b.cubic_to(x0, y0 + rad - k, x0 + rad - k, y0, x0 + rad, y0);
    b.close();
    let Some(path) = b.finish() else {
        return;
    };
    let mut paint = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    paint.set_color(c);
    p.pixmap
        .fill_path(&path, &paint, FillRule::Winding, window, None);
    if let Some((ec, width)) = edge {
        paint.set_color(ec);
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        p.pixmap.stroke_path(&path, &paint, &stroke, window, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use owlkit::tiny_skia::Pixmap;

    #[test]
    fn a_surface_smaller_than_its_margins_draws_nothing_and_does_not_panic() {
        for (w, h) in [(1.0, 1.0), (20.0, 600.0), (600.0, 20.0)] {
            let l = Layout::of(1.0, (w, h));
            for r in [l.panel, l.header, l.field, l.list, l.hints] {
                assert!(r.width >= 0.0 && r.height >= 0.0, "{w}x{h}: {r:?}");
            }
            let mut pixmap = Pixmap::new(w as u32, h as u32).unwrap();
            let mut canvas = Canvas::over(pixmap.data_mut(), w as u32, h as u32, 0, 0).unwrap();
            let c = Color::from_rgba8(1, 2, 3, 255);
            panel_shape(&mut canvas, l.panel, 12.0, c, (c, 1.0));
            // A box with a negative side, as a caller's arithmetic can make.
            let r = Rect {
                width: -5.0,
                ..l.panel
            };
            rounded(&mut canvas, r, 12.0, c, None);
        }
    }
}
