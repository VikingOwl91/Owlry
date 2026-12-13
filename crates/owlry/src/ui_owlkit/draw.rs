//! One frame of the launcher, painted on the CPU into the surface's buffer:
//! the panel, the mode and the tabs, the search field, the rows in view and
//! the hints. Sizes are the GTK client's (`resources/base.css`), in logical
//! pixels times the scale `s`.

use owlkit::Rect;
use owlkit::canvas::Canvas;
use owlkit::cosmic_text::SwashCache;
use owlkit::icons::Icons;
use owlkit::kit::{self, Fonts, Input, Memory, TextField, Ui};
use owlkit::text::{self, Align, Line, Lines, Public, Style, Text};
use owlkit::tiny_skia::{
    self, Color, FillRule, FilterQuality, Mask, Paint, Path, PathBuilder, Pixmap, PixmapPaint,
    PremultipliedColorU8, Stroke, Transform,
};

use super::fallback::Fallback;
use super::model::{Model, Part};
use super::palette::Palette;
use crate::providers::LaunchItem;
use crate::ui::highlight::should_highlight;
use crate::ui::icon::{self, IconKind};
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

// The look of the parts, from the GTK client's `resources/base.css`, in
// logical pixels; alphas are a colour's opacity over the panel.
/// The panel's fill and its edge.
const PANEL_ALPHA: f32 = 0.95;
const PANEL_EDGE_ALPHA: f32 = 0.6;
/// The field and the selected row round this much less than the panel.
const INNER_ROUNDING: f32 = 4.0;
/// Pills: the mode, the tabs and the badges.
const PILL_RADIUS: f32 = 6.0;
/// The mode pill: its fill, and its text's inset on each side.
const MODE_ALPHA: f32 = 0.15;
const MODE_PAD: f32 = 12.0;
/// A tab: its text's padding on each side, the gap to the next tab, how far
/// it sits inside the header above and below, and its fill on and off.
const TAB_PAD: f32 = 10.0;
const TAB_GAP: f32 = 4.0;
const TAB_INSET: f32 = 2.0;
const TAB_ON_ALPHA: f32 = 0.25;
const TAB_OFF_ALPHA: f32 = 0.6;
/// The search field: its fill, its focused edge, its text's inset.
const FIELD_ALPHA: f32 = 0.8;
const FIELD_EDGE: f32 = 2.0;
const FIELD_PAD: f32 = 16.0;
/// A row: its padding, the selected row's fill, a text or emoji icon's
/// size, and its text lines' height as a multiple of their size (the GTK
/// row's line box, taller than [`LINE`]).
const ROW_PAD: f32 = 12.0;
const SELECTED_ALPHA: f32 = 0.18;
/// A row that answers the query directly (`.owlry-result-highlight`): its
/// fill, and the accent edge on its left.
const ANSWER_ALPHA: f32 = 0.08;
const ANSWER_EDGE: f32 = 3.0;
const GLYPH_ICON: f32 = 24.0;
const ROW_LINE: f32 = 1.5;
/// A row's provider badge: height, text padding on each side, fill.
const BADGE_HEIGHT: f32 = 20.0;
const BADGE_PAD: f32 = 8.0;
const BADGE_ALPHA: f32 = 0.2;
/// A result's tag badges (`.owlry-tag-badge`): how many, their text's
/// padding on each side and above and below, their rounding, their fill,
/// the gap to the name and between two.
const TAGS: usize = 3;
const TAG_PAD: f32 = 6.0;
const TAG_PAD_Y: f32 = 1.0;
const TAG_RADIUS: f32 = 4.0;
const TAG_ALPHA: f32 = 0.5;
const TAG_GAP: f32 = 4.0;
const NAME_TAG_GAP: f32 = 8.0;
/// The scroll thumb at the list's right edge: its width, its distance from
/// the edge (inside a row's padding, clear of the badge) and its least
/// height.
const THUMB: f32 = 4.0;
const THUMB_INSET: f32 = 3.0;
const THUMB_MIN: f32 = 24.0;

/// The fonts, the lines kept between frames, the icon theme, and what
/// owlkit's text field keeps between frames (its focus).
pub struct Painter {
    pub fonts: Fonts,
    /// Fonts loaded for text owlkit's own cannot draw.
    fallback: Fallback,
    pub lines: Lines,
    pub icons: Icons,
    /// Where the tabs were painted last, in the tab order, for clicks.
    pub tabs: Vec<Rect>,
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
            fallback: Fallback::default(),
            // The rows in view, their descriptions, badges and tags, each
            // drawn and measured, and the tabs: over a hundred lines a frame,
            // more than a generation of `Lines::default` holds.
            lines: Lines::with_capacity(2 * text::LINES),
            icons,
            tabs: Vec::new(),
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
        // Before the line is shaped, and kept: a kept line with an empty box
        // in it would stay that way.
        let shown = match &t {
            Text::Kept(public) => public.as_str(),
            Text::Once(s) => s,
        };
        self.fallback.cover(fonts, family, shown);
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
        self.fallback.cover(fonts, family, t);
        text::width(self.lines.get(Public::shown(t), style, f32::MAX, || {
            text::shape(fonts, family, t, style, f32::MAX)
        }))
    }
}

/// How many rows fit in a surface `h` logical pixels tall: between the
/// list's top and the hints line, a gap above it, as [`Layout::of`] places
/// them.
fn rows_in_view(h: f32) -> usize {
    let list_top = MARGIN + PAD + HEADER + 2.0 * GAP + FIELD + GAP;
    let hints_top = h - MARGIN - PAD - HINTS;
    ((hints_top - GAP - list_top) / ROW).floor().max(1.0) as usize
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

    /// The row in view at the buffer point `(x, y)`, counted from the top
    /// of the view, at scale `s`.
    pub fn row_at(&self, (x, y): (f32, f32), s: f32) -> Option<usize> {
        if !self.list.contains(x, y) {
            return None;
        }
        Some(((y - self.list.y) / (ROW * s)) as usize).filter(|&row| row < self.rows)
    }

    /// Where `part` is; none for a row past the ones in view.
    pub fn of_part(&self, part: Part) -> Option<Rect> {
        Some(match part {
            Part::Header => self.header,
            Part::Field => self.field,
            Part::List => self.list,
            Part::Row(i) if i < self.rows => {
                let height = self.list.height / self.rows as f32;
                Rect {
                    y: self.list.y + i as f32 * height,
                    height,
                    ..self.list
                }
            }
            Part::Row(_) => return None,
            Part::Hints => self.hints,
        })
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
        with_alpha(pal.bg, PANEL_ALPHA),
        (with_alpha(pal.border, PANEL_EDGE_ALPHA), s),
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

/// What every part of a frame paints with: the scale, the appearance's
/// font size and (scaled) corner radius, and the palette.
struct Pen<'a> {
    s: f32,
    font: f32,
    radius: f32,
    pal: &'a Palette,
}

impl Pen<'_> {
    /// `v` logical pixels, in buffer pixels.
    fn px(&self, v: f32) -> f32 {
        v * self.s
    }

    /// The appearance's text size less `less` logical pixels, in buffer
    /// pixels, never below one: `font_size` is the user's and unchecked, and
    /// a zero size panics the text stack.
    fn size(&self, less: f32) -> f32 {
        ((self.font - less) * self.s).max(1.0)
    }

    /// Plain text `less` logical pixels smaller than the appearance's size.
    fn text(&self, less: f32) -> Style {
        Style::plain(self.size(less))
    }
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
    let l = Layout::of(s, (w, h));
    let pen = Pen {
        s,
        font: m.config.appearance.font_size as f32,
        radius: m.config.appearance.border_radius as f32 * s,
        pal: &m.palette,
    };
    let reach = REACH * s;
    if p.near(l.header, reach) {
        header(p, painter, &pen, m, l.header);
    }
    if p.near(l.field, reach) {
        field(p, painter, &pen, (&mut m.edit, &m.placeholder), l.field);
    }
    rows(p, painter, &pen, m, &l);
    // Over the rows, and on every band: a row repainted alone takes its
    // piece of the thumb with it.
    if let Some(r) = thumb(l.list, l.rows, m.results.len(), m.top, s)
        && p.near(r, reach)
    {
        rounded(p, r, r.width / 2.0, pen.pal.text_secondary, None);
    }
    if p.near(l.hints, reach) {
        let hints = Text::Kept(Public::shown(&m.hints));
        let muted = pen.pal.text_secondary;
        painter.text(p, hints, l.hints, pen.text(2.0), muted, Align::Center);
    }
}

/// The tabs, right; the mode pill, left, in the room they leave.
fn header(p: &mut Canvas<'_>, painter: &mut Painter, pen: &Pen<'_>, m: &Model, r: Rect) {
    let tab_style = pen.text(3.0);
    let mut tabs = Vec::with_capacity(m.tab_order.len());
    let mut tx = r.x + r.width;
    for (i, ptype) in m.tab_order.iter().enumerate().rev() {
        let label = labels::tab_label(i, &labels::meta(ptype, &m.descs));
        let tw = painter.width(&label, tab_style) + pen.px(2.0 * TAB_PAD);
        tx -= tw;
        let tab = Rect {
            x: tx,
            y: r.y + pen.px(TAB_INSET),
            width: tw,
            height: pen.px(HEADER - 2.0 * TAB_INSET),
        };
        let on = m.filter.is_enabled(ptype.clone());
        let badge = pen.pal.badge(&ptype.to_string());
        let fill = if on {
            with_alpha(badge, TAB_ON_ALPHA)
        } else {
            with_alpha(pen.pal.bg_secondary, TAB_OFF_ALPHA)
        };
        rounded(p, tab, pen.px(PILL_RADIUS), fill, None);
        let c = if on { badge } else { pen.pal.text_secondary };
        let label = Text::Kept(Public::shown(&label));
        painter.text(p, label, tab, tab_style, c, Align::Center);
        tabs.push(tab);
        tx -= pen.px(TAB_GAP);
    }
    tabs.reverse();
    painter.tabs = tabs;
    let mode_style = pen.text(2.0);
    // A pixel of slack: shaped to its own width exactly, a line can round
    // over and end in an ellipsis. At most the room the tabs leave, so a
    // long submenu title ends in an ellipsis instead of running under them.
    let mode_w = (painter.width(&m.mode, mode_style).ceil() + 1.0 + pen.px(2.0 * MODE_PAD))
        .min((tx - r.x).max(0.0));
    let pill = Rect {
        width: mode_w,
        height: pen.px(HEADER),
        ..r
    };
    let accent = pen.pal.accent;
    rounded(
        p,
        pill,
        pen.px(PILL_RADIUS),
        with_alpha(accent, MODE_ALPHA),
        None,
    );
    let text = inset(pill, pen.px(MODE_PAD));
    painter.text(
        p,
        Text::Kept(Public::shown(&m.mode)),
        text,
        mode_style,
        accent,
        Align::Left,
    );
}

/// The search field, focused: its box, then owlkit's text field in it.
fn field(
    p: &mut Canvas<'_>,
    painter: &mut Painter,
    pen: &Pen<'_>,
    (edit, placeholder): (&mut TextField, &str),
    r: Rect,
) {
    let fill = with_alpha(pen.pal.bg_secondary, FIELD_ALPHA);
    let edge = (pen.pal.accent, pen.px(FIELD_EDGE));
    rounded(p, r, pen.radius - pen.px(INNER_ROUNDING), fill, Some(edge));
    let text_r = Rect {
        x: r.x + pen.px(FIELD_PAD),
        width: r.width - pen.px(2.0 * FIELD_PAD),
        ..r
    };
    // Focused from the first frame, never by a key, so no ring shows.
    painter.mem.focus.set(FIELD_ID);
    // The kit shapes the field's text itself; what is typed or pasted can
    // be in any script.
    let fonts = &mut painter.fonts;
    (painter.fallback).cover(&mut fonts.system, &fonts.family, edit.text());
    let mut ui = Ui::new(
        p,
        &mut painter.fonts,
        &pen.pal.field,
        pen.s,
        &painter.input,
        &mut painter.mem,
    );
    ui.text_field(FIELD_ID, text_r, edit, placeholder, pen.font);
    ui.finish();
}

/// The rows in view, the selected one, the one under the pointer and the
/// direct answers marked.
fn rows(p: &mut Canvas<'_>, painter: &mut Painter, pen: &Pen<'_>, m: &Model, l: &Layout) {
    let reach = REACH * pen.s;
    for (i, item) in m.results.iter().enumerate().skip(m.top).take(l.rows) {
        let r = Rect {
            y: l.list.y + (i - m.top) as f32 * ROW * pen.s,
            height: pen.px(ROW),
            ..l.list
        };
        if !p.near(r, reach) {
            continue;
        }
        let selected = i == m.selected;
        let answer = should_highlight(item, &m.answered);
        let rad = pen.radius - pen.px(INNER_ROUNDING);
        // The selected row's fill over the hover's, the hover's over an
        // answer's, as GTK's `:selected` and `:hover` over the highlight.
        let fill = if selected {
            Some(with_alpha(pen.pal.accent, SELECTED_ALPHA))
        } else if m.hovered == Some(i - m.top) {
            Some(pen.pal.bg_secondary)
        } else if answer {
            Some(with_alpha(pen.pal.accent, ANSWER_ALPHA))
        } else {
            None
        };
        if let Some(fill) = fill {
            rounded(p, r, rad, fill, None);
        }
        if answer {
            left_edge(p, r, rad, pen.px(ANSWER_EDGE), pen.pal.accent);
        }
        row(p, painter, pen, item, r, selected);
    }
}

/// Where the scroll thumb sits in `list`: `rows` of `len` results in view
/// from `top`, at scale `s`. Its height is the share of the results in view
/// and its place the share scrolled past. None when every result is in
/// view. It only shows the place; the wheel and the keys scroll.
fn thumb(list: Rect, rows: usize, len: usize, top: usize, s: f32) -> Option<Rect> {
    let hidden = len.checked_sub(rows).filter(|&hidden| hidden > 0)?;
    let height = (list.height * rows as f32 / len as f32)
        .max(THUMB_MIN * s)
        .min(list.height);
    let scrolled = top.min(hidden) as f32 / hidden as f32;
    Some(Rect {
        x: list.x + list.width - (THUMB_INSET + THUMB) * s,
        y: list.y + (list.height - height) * scrolled,
        width: THUMB * s,
        height,
    })
}

/// One result: its icon, its name (and its tags) over its description, its
/// provider badge.
fn row(
    p: &mut Canvas<'_>,
    painter: &mut Painter,
    pen: &Pen<'_>,
    item: &LaunchItem,
    r: Rect,
    selected: bool,
) {
    let pad = pen.px(ROW_PAD);
    let icon = pen.px(ICON);
    let ix = r.x + pad;
    let icon_r = Rect {
        x: ix,
        y: r.y + (r.height - icon) / 2.0,
        width: icon,
        height: icon,
    };
    icon_of(p, painter, pen, item, icon_r);

    let provider = item.provider.to_string();
    let badge_style = Style {
        size: pen.size(4.0),
        weight: 600,
        spacing: pen.px(0.5),
    };
    let badge_text = provider.to_uppercase();
    let bw = painter.width(&badge_text, badge_style) + pen.px(2.0 * BADGE_PAD);
    let badge_r = Rect {
        x: r.x + r.width - pad - bw,
        y: r.y + (r.height - pen.px(BADGE_HEIGHT)) / 2.0,
        width: bw,
        height: pen.px(BADGE_HEIGHT),
    };
    let bc = pen.pal.badge(&provider);
    rounded(
        p,
        badge_r,
        pen.px(PILL_RADIUS),
        with_alpha(bc, BADGE_ALPHA),
        None,
    );
    let badge = Text::Kept(Public::shown(&badge_text));
    painter.text(p, badge, badge_r, badge_style, bc, Align::Center);

    let tx = ix + icon + pad;
    let tw = (badge_r.x - pad - tx).max(1.0);
    // On the selected row's faint accent fill, the theme's text: the
    // colour owlkit holds to contrast on every ground.
    let (name_c, desc_c) = if selected {
        (pen.pal.text, pen.pal.text)
    } else {
        (pen.pal.text, pen.pal.text_secondary)
    };
    let name_style = Style {
        size: pen.size(0.0),
        weight: 500,
        spacing: 0.0,
    };
    let line = |y, height| Rect {
        x: tx,
        y,
        width: tw,
        height,
    };
    let name_r = match &item.description {
        None => line(r.y, r.height),
        Some(desc) => {
            let name_h = pen.size(0.0) * ROW_LINE;
            let desc_h = pen.size(2.0) * ROW_LINE;
            let top = r.y + (r.height - name_h - desc_h) / 2.0;
            let desc = Text::Kept(Public::shown(desc));
            let desc_r = line(top + name_h, desc_h);
            painter.text(p, desc, desc_r, pen.text(2.0), desc_c, Align::Left);
            line(top, name_h)
        }
    };
    let name_r = tags(
        p,
        painter,
        pen,
        item,
        name_r,
        (&item.name, name_style),
        selected,
    );
    let name = Text::Kept(Public::shown(&item.name));
    painter.text(p, name, name_r, name_style, name_c, Align::Left);
}

/// Up to [`TAGS`] of the item's tags, as badges after its name on the line
/// `r`, the last ones left out until the name keeps half the line or all it
/// needs. Returns the room left for the name.
fn tags(
    p: &mut Canvas<'_>,
    painter: &mut Painter,
    pen: &Pen<'_>,
    item: &LaunchItem,
    r: Rect,
    (name, name_style): (&str, Style),
    selected: bool,
) -> Rect {
    let style = Style {
        size: pen.size(4.0),
        weight: 500,
        spacing: 0.0,
    };
    let shown = &item.tags[..item.tags.len().min(TAGS)];
    let widths: Vec<f32> = shown
        .iter()
        .map(|t| painter.width(t, style) + pen.px(2.0 * TAG_PAD))
        .collect();
    // A pixel of slack, as for the mode pill: a line shaped to its own width
    // can round over and end in an ellipsis.
    let name_w = painter.width(name, name_style).ceil() + 1.0;
    let gaps = (pen.px(NAME_TAG_GAP), pen.px(TAG_GAP));
    let kept = badges_kept(&widths, name_w, r.width, gaps);
    if kept == 0 {
        return r;
    }
    let name_r = Rect {
        width: name_w.min(r.width - badges_width(&widths[..kept], gaps)),
        ..r
    };
    let height = style.size * LINE + pen.px(2.0 * TAG_PAD_Y);
    let mut x = name_r.x + name_r.width + pen.px(NAME_TAG_GAP);
    let fill = with_alpha(pen.pal.border, TAG_ALPHA);
    // On the selected row, the theme's text, as the name there.
    let c = if selected {
        pen.pal.text
    } else {
        pen.pal.text_secondary
    };
    for (tag, &width) in shown.iter().zip(&widths).take(kept) {
        let badge = Rect {
            x,
            y: r.y + (r.height - height) / 2.0,
            width,
            height,
        };
        rounded(p, badge, pen.px(TAG_RADIUS), fill, None);
        painter.text(
            p,
            Text::Kept(Public::shown(tag)),
            badge,
            style,
            c,
            Align::Center,
        );
        x += width + pen.px(TAG_GAP);
    }
    name_r
}

/// The row's icon, as the GTK row picks it: `text:` and emoji as text, a
/// path as a file, a name from the icon theme, else the provider's default.
/// A `-symbolic` icon takes the text's colour, as in GTK.
fn icon_of(p: &mut Canvas<'_>, painter: &mut Painter, pen: &Pen<'_>, item: &LaunchItem, r: Rect) {
    let name = match item.icon.as_deref().map(icon::kind) {
        Some(IconKind::Text(t)) => {
            let glyph = Style::plain(pen.px(GLYPH_ICON));
            painter.text(
                p,
                Text::Kept(Public::shown(t)),
                r,
                glyph,
                pen.pal.text,
                Align::Center,
            );
            return;
        }
        // The GTK client's bundled icons are GResources, not files.
        Some(IconKind::Resource(_)) | None => icon::default_for(&item.provider),
        Some(IconKind::Path(t) | IconKind::Name(t)) => t,
    };
    let px = r.width.round() as u32;
    // A `-symbolic` icon (every provider default is one) is a copy in the
    // text's colour; any other is the cache's own pixmap, not a copy of it
    // per row and frame.
    let (tinted, shared);
    let pixmap = if is_symbolic(name) {
        let Some(mut icon) = painter.icons.get(name, px) else {
            return;
        };
        tint(&mut icon, pen.pal.text);
        tinted = icon;
        tinted.as_ref()
    } else {
        let Some(icon) = painter.icons.get_shared(name, px) else {
            return;
        };
        shared = icon;
        (*shared).as_ref()
    };
    p.pixmap.draw_pixmap(
        r.x as i32 - p.x,
        r.y as i32 - p.y,
        pixmap,
        &PixmapPaint {
            quality: FilterQuality::Bilinear,
            ..PixmapPaint::default()
        },
        Transform::identity(),
        None,
    );
}

/// How many of the badges `widths` wide fit after a name `name_w` wide on
/// a line `line_w` wide, with `gaps` (after the name, between two badges):
/// the last ones are left out until the name keeps half the line or all it
/// needs.
fn badges_kept(widths: &[f32], name_w: f32, line_w: f32, gaps: (f32, f32)) -> usize {
    let wanted = name_w.min(line_w / 2.0);
    (1..=widths.len())
        .rev()
        .find(|&n| line_w - badges_width(&widths[..n], gaps) >= wanted)
        .unwrap_or(0)
}

/// How wide the badges `widths` set after a name, gaps included.
fn badges_width(widths: &[f32], (after_name, between): (f32, f32)) -> f32 {
    if widths.is_empty() {
        return 0.0;
    }
    after_name + between * (widths.len() - 1) as f32 + widths.iter().sum::<f32>()
}

/// Paints every pixel of `icon` in `c`, keeping how much of it the icon
/// covers: a symbolic icon recoloured, as GTK recolours one.
fn tint(icon: &mut Pixmap, c: Color) {
    let c = c.premultiply().to_color_u8();
    for px in icon.pixels_mut() {
        let cover = u16::from(px.alpha());
        let scale = |v: u8| ((u16::from(v) * cover + 127) / 255) as u8;
        // `c` is premultiplied, so each channel stays within the alpha.
        if let Some(t) = PremultipliedColorU8::from_rgba(
            scale(c.red()),
            scale(c.green()),
            scale(c.blue()),
            scale(c.alpha()),
        ) {
            *px = t;
        }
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
    let Some(path) = rounded_path(r, rad) else {
        return;
    };
    let window = window_of(p);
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

/// Whether the icon `name` is a symbolic one, drawn in the text's colour: a
/// theme name ending in `-symbolic`, or a file whose name does before its
/// extension. A theme name keeps its dots (`org.gnome.Settings-symbolic`).
fn is_symbolic(name: &str) -> bool {
    let stem = match icon::kind(name) {
        IconKind::Path(path) => std::path::Path::new(path)
            .file_stem()
            .and_then(|s| s.to_str()),
        _ => Some(name),
    };
    stem.is_some_and(|s| s.ends_with("-symbolic"))
}

/// The left `width` of `r` rounded by `rad`, in `c`: an edge that follows
/// the corners, as a CSS `border-left` on a rounded box does.
///
/// Drawn through a canvas over only the pixel rows `r` touches (and one on
/// each side, for antialiasing), so its mask is a row's size, not the whole
/// canvas's: tiny-skia takes a mask only the size of the pixmap it draws
/// into.
fn left_edge(p: &mut Canvas<'_>, r: Rect, rad: f32, width: f32, c: Color) {
    let (w, h) = (p.pixmap.width(), p.pixmap.height());
    let row_of = |y: f32| (y - p.y as f32).clamp(0.0, h as f32) as u32;
    let y0 = row_of(r.y.floor() - 1.0);
    let y1 = row_of((r.y + r.height).ceil() + 1.0);
    let stride = w as usize * 4;
    let (x, y) = (p.x, p.y + y0 as i32);
    let rows = &mut p.pixmap.data_mut()[y0 as usize * stride..y1 as usize * stride];
    if let Some(mut band) = Canvas::over(rows, w, y1 - y0, x, y) {
        masked_left_edge(&mut band, r, rad, width, c);
    }
}

/// [`left_edge`] drawn with a mask the size of all of `p`.
fn masked_left_edge(p: &mut Canvas<'_>, r: Rect, rad: f32, width: f32, c: Color) {
    let window = window_of(p);
    let (Some(path), Some(strip), Some(mut mask)) = (
        rounded_path(r, rad),
        tiny_skia::Rect::from_xywh(r.x, r.y, width, r.height),
        Mask::new(p.pixmap.width(), p.pixmap.height()),
    ) else {
        return;
    };
    mask.fill_path(
        &PathBuilder::from_rect(strip),
        FillRule::Winding,
        true,
        window,
    );
    let mut paint = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    paint.set_color(c);
    p.pixmap
        .fill_path(&path, &paint, FillRule::Winding, window, Some(&mask));
}

/// Moves frame coordinates into the canvas's window. Paths are built in
/// frame coordinates: built in the window's own numbers, their curves would
/// round differently in a band than in the whole frame, and a repainted
/// band would not meet the pixels around it.
fn window_of(p: &Canvas<'_>) -> Transform {
    Transform::from_translate(-p.x as f32, -p.y as f32)
}

/// The outline of `r` with corners of radius `rad`, in frame coordinates.
fn rounded_path(r: Rect, rad: f32) -> Option<Path> {
    // `clamp` panics when its upper bound is below the lower one.
    let rad = rad.clamp(0.0, (r.width.min(r.height) / 2.0).max(0.0));
    let (x0, y0) = (r.x, r.y);
    let (x1, y1) = (x0 + r.width, y0 + r.height);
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
    b.finish()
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

    #[test]
    fn a_point_finds_its_row_in_view() {
        let (s, size) = (1.5, (900.0, 975.0));
        let l = Layout::of(s, size);
        let x = l.list.x + 10.0;
        assert_eq!(l.row_at((x, l.list.y), s), Some(0));
        assert_eq!(l.row_at((x, l.list.y + 2.5 * ROW * s), s), Some(2));
        assert_eq!(l.row_at((x, l.list.y - 1.0), s), None, "above the list");
        assert_eq!(l.row_at((l.list.x - 1.0, l.list.y), s), None, "beside it");
        let last = l.list.y + l.list.height - 1.0;
        assert_eq!(l.row_at((x, last), s), Some(l.rows - 1));
    }

    #[test]
    fn tags_give_way_to_the_name() {
        let gaps = (8.0, 4.0);
        let widths = [50.0, 60.0, 40.0];
        // 8 + 50 + 4 + 60 + 4 + 40 = 166 after the name.
        assert_eq!(badges_width(&widths, gaps), 166.0);
        assert_eq!(badges_width(&[], gaps), 0.0);
        // Room for the name and every tag.
        assert_eq!(badges_kept(&widths, 100.0, 300.0, gaps), 3);
        // A long name keeps half the line: 300 - 166 < 150, 300 - 122 >= 150.
        assert_eq!(badges_kept(&widths, 500.0, 300.0, gaps), 2);
        // A short name on a narrow line: it needs 60 of 120.
        assert_eq!(badges_kept(&widths, 60.0, 120.0, gaps), 1);
        assert_eq!(badges_kept(&widths, 60.0, 100.0, gaps), 0);
        assert_eq!(badges_kept(&[], 60.0, 300.0, gaps), 0);
    }

    #[test]
    fn the_left_edge_paints_what_a_whole_canvas_mask_paints() {
        let c = Color::from_rgba8(200, 90, 30, 255);
        // A row on fractional pixels, one at the window's top and bottom
        // edges (clamped), and windows that start below the frame's top.
        let rects = [
            Rect {
                x: 10.3,
                y: 20.6,
                width: 300.0,
                height: 57.4,
            },
            Rect {
                x: 4.0,
                y: -6.5,
                width: 200.0,
                height: 30.0,
            },
            Rect {
                x: 4.0,
                y: 90.5,
                width: 200.0,
                height: 30.0,
            },
        ];
        for (wy, r) in [0, 37].into_iter().flat_map(|wy| rects.map(|r| (wy, r))) {
            let (w, h) = (320, 100);
            let paint = |f: fn(&mut Canvas<'_>, Rect, f32, f32, Color)| {
                let mut pixmap = Pixmap::new(w, h).unwrap();
                let mut canvas = Canvas::over(pixmap.data_mut(), w, h, 0, wy).unwrap();
                let r = Rect {
                    y: r.y + wy as f32,
                    ..r
                };
                f(&mut canvas, r, 9.5, 4.5, c);
                pixmap
            };
            let (band, whole) = (paint(left_edge), paint(masked_left_edge));
            assert!(
                whole.pixels().iter().any(|p| p.alpha() > 0),
                "{r:?}: nothing drawn"
            );
            assert!(band.data() == whole.data(), "{r:?} in a window at {wy}");
        }
    }

    #[test]
    fn the_scroll_thumb_shows_how_far_the_list_is_scrolled() {
        let list = Rect {
            x: 28.0,
            y: 132.0,
            width: 600.0,
            height: 420.0,
        };
        // Everything in view, or nothing to show: no thumb.
        assert!(thumb(list, 7, 7, 0, 1.0).is_none());
        assert!(thumb(list, 7, 3, 0, 1.0).is_none());
        assert!(thumb(list, 7, 0, 0, 1.0).is_none());

        // 7 of 14 in view: half the list's height, from the top to the end.
        let at = |top| thumb(list, 7, 14, top, 1.0).unwrap();
        assert_eq!((at(0).y, at(0).height), (132.0, 210.0));
        assert_eq!(at(7).y + at(7).height, list.y + list.height);
        assert!(at(0).y < at(3).y && at(3).y < at(7).y);
        // A top past the end (results replaced, not yet clamped) stays in.
        assert_eq!(at(99).y, at(7).y);
        // Inside the row's padding, right of where a badge ends.
        assert_eq!(at(0).x + at(0).width, list.x + list.width - THUMB_INSET);
        assert!(at(0).x > list.x + list.width - ROW_PAD);

        // A long list keeps a thumb worth seeing, and it scales.
        let long = thumb(list, 7, 5000, 0, 1.0).unwrap();
        assert_eq!(long.height, THUMB_MIN);
        let scaled = thumb(list, 7, 5000, 0, 2.0).unwrap();
        assert_eq!(
            (scaled.width, scaled.height),
            (2.0 * THUMB, 2.0 * THUMB_MIN)
        );
        let end = thumb(list, 7, 5000, 4993, 1.0).unwrap();
        assert_eq!(end.y + end.height, list.y + list.height);
    }

    #[test]
    fn symbolic_icons_by_name_and_by_path() {
        assert!(is_symbolic("edit-copy-symbolic"));
        assert!(is_symbolic("org.gnome.Settings-symbolic"));
        assert!(is_symbolic(
            "/usr/share/icons/hicolor/scalable/apps/foo-symbolic.svg"
        ));
        assert!(is_symbolic("/opt/x/org.gnome.Settings-symbolic.png"));
        assert!(!is_symbolic("firefox"));
        assert!(!is_symbolic("/usr/share/pixmaps/foo.svg"));
        assert!(!is_symbolic("/opt/x/foo-symbolic.d/bar.svg"));
    }

    #[test]
    fn a_tinted_icon_takes_the_colour_and_keeps_its_cover() {
        let mut icon = Pixmap::new(3, 1).unwrap();
        let grey = |a| PremultipliedColorU8::from_rgba(a / 4, a / 4, a / 4, a).unwrap();
        icon.pixels_mut()
            .copy_from_slice(&[grey(0), grey(128), grey(255)]);
        tint(&mut icon, Color::from_rgba8(255, 0, 100, 255));
        let px: Vec<_> = icon
            .pixels()
            .iter()
            .map(|p| (p.red(), p.green(), p.blue(), p.alpha()))
            .collect();
        assert_eq!(px, [(0, 0, 0, 0), (128, 0, 50, 128), (255, 0, 100, 255)]);
    }

    #[test]
    fn a_tiny_font_size_draws_without_panicking() {
        use crate::providers::{ItemActivation, ItemSource, ProviderType};
        let item = LaunchItem {
            id: "htop".into(),
            name: "htop".into(),
            description: Some("Process viewer".into()),
            icon: None,
            provider: ProviderType::Command,
            command: "htop".into(),
            terminal: false,
            activation: ItemActivation::Launch,
            tags: Vec::new(),
            source: ItemSource::Core,
        };
        let icons = Icons::new(owlkit::icons::Dirs::from_env(), "Adwaita");
        let mut painter = Painter::load(icons);
        let (w, h) = (600, 440);
        for font_size in 0..=5 {
            let palette = Palette::of(&owlkit::Variant::apex(owlkit::Flavor::Neon));
            let mut m = Model::sample(palette, "ht", vec![item.clone()]);
            m.config.appearance.font_size = font_size;
            let mut pixmap = Pixmap::new(w, h).unwrap();
            let mut canvas = Canvas::over(pixmap.data_mut(), w, h, 0, 0).unwrap();
            frame(
                &mut canvas,
                &mut painter,
                &mut m,
                1.0,
                (w as f32, h as f32),
                true,
            );
        }
    }
}
