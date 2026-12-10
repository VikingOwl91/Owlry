//! The Wayland side of the owlkit client: one wlr-layer-shell surface on
//! the overlay layer, anchored top with the GTK client's size and margin,
//! holding the keyboard exclusively. Frames are painted on the CPU into
//! wl_shm, one out at a time. The window setup follows owlpolkit's
//! `src/window.rs`.

use std::time::Duration;

use owlkit::canvas::Canvas;
use owlkit::frame;
use owlkit::scale::{self, Fractional, Scale, ScaleHandler, Scaler};
use owlkit::{Bands, Rect, Region};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, FrameCallbackData};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::futures::Scheduler;
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::{self, EventLoop, LoopHandle, RegistrationToken};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    Shape, WpCursorShapeDeviceV1,
};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{
    KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers,
};
use smithay_client_toolkit::seat::pointer::cursor_shape::CursorShapeManager;
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::touch::TouchHandler;
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::slot::{Buffer, SlotPool};
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_dispatch2, delegate_registry, registry_handlers};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{
    wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface, wl_touch,
};
use wayland_client::{Connection, QueueHandle};

use super::draw::{self, Painter};
use super::model::{After, Cmd, Look, Model, Part};
use crate::providers::LaunchItem;
use owlkit::kit::{Input, Key, Mods, Press};
use owlkit::wl::{Gesture, Pointed};

use owlkit::clipboard::{self, Board, ClipboardHandler};

/// The layer surface's namespace, for compositor rules.
const NAMESPACE: &str = "owlry";
/// The search waits this long after the last key (the GTK client's).
const DEBOUNCE: Duration = Duration::from_millis(50);
/// The panel's distance from the top of the output (the GTK client's).
const TOP_MARGIN: i32 = 200;

/// The empty panel of one frame size, as rows: a band starts from them
/// instead of blending the panel's translucent fill and edge again. Only
/// the rows the corners reach differ from one another; every row between
/// them is the same, so one is kept for all.
struct Ground {
    /// Frame size and scale it was painted for.
    key: (u32, u32, Scale),
    /// Rows `0..split.0`, one row, rows `split.1..h`.
    top: Vec<u8>,
    middle: Vec<u8>,
    bottom: Vec<u8>,
    split: (u32, u32),
}

impl Ground {
    /// The empty panel of a frame `(w, h)`, painted by `paint` straight
    /// into the rows kept (no whole frame is allocated): the corners' rows
    /// end at `split`, and one row stands for all between.
    fn paint(
        (w, h): (u32, u32),
        scale: Scale,
        split: (u32, u32),
        mut paint: impl FnMut(&mut Canvas<'_>),
    ) -> Ground {
        let stride = w as usize * 4;
        let mut rows = |y0: u32, y1: u32| {
            let mut bytes = vec![0u8; (y1 - y0) as usize * stride];
            if let Some(mut canvas) = Canvas::over(&mut bytes, w, y1 - y0, 0, y0 as i32) {
                paint(&mut canvas);
            }
            bytes
        };
        // A row painted alone comes out a shade off: tiny-skia's antialiasing
        // differs at a canvas's top and bottom edge. Paint a few rows of the
        // straight part and keep one from their middle.
        let middle = if split.0 < split.1 {
            let (y0, y1) = (split.0, (split.0 + 9).min(split.1));
            let at = (y1 - y0) as usize / 2 * stride;
            rows(y0, y1)[at..at + stride].to_vec()
        } else {
            Vec::new()
        };
        Ground {
            key: (w, h, scale),
            top: rows(0, split.0),
            middle,
            bottom: rows(split.1, h),
            split,
        }
    }

    /// Fills `rows`, the frame's rows from `y0` on, with the empty panel.
    fn fill(&self, rows: &mut [u8], y0: u32, stride: usize) {
        for (i, row) in rows.chunks_exact_mut(stride).enumerate() {
            let y = y0 as usize + i;
            let src = if y < self.split.0 as usize {
                &self.top[y * stride..(y + 1) * stride]
            } else if y >= self.split.1 as usize {
                let y = y - self.split.1 as usize;
                &self.bottom[y * stride..(y + 1) * stride]
            } else {
                &self.middle[..]
            };
            row.copy_from_slice(src);
        }
    }
}

/// What the frame on screen shows, at what size and scale: the next frame
/// repaints only the parts that differ from it.
struct Shown {
    look: Look,
    size: (u32, u32),
    scale: Scale,
}

/// A search's number, its query and its results.
type Answer = Option<(u64, String, Vec<LaunchItem>)>;

struct App {
    registry: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    format: Option<wl_shm::Format>,
    conn: Connection,
    qh: QueueHandle<App>,
    handle: LoopHandle<'static, App>,
    keyboards: Vec<(wl_seat::WlSeat, wl_keyboard::WlKeyboard)>,
    mods: Modifiers,
    /// Each seat's pointer, with its cursor-shape device when the
    /// compositor offers one.
    pointers: Vec<Pointer>,
    cursor_shape: Option<CursorShapeManager>,
    /// Each seat's touch, and the first finger's tap or drag.
    touches: Vec<(wl_seat::WlSeat, wl_touch::WlTouch)>,
    gesture: Gesture<()>,
    /// Where the pointer is, its clicks, and the scroll not yet a whole
    /// row, as `owlkit::wl` reads the pointer.
    input: Input,
    board: Board<App>,
    layer: LayerSurface,
    scaler: Option<Scaler>,
    scale: Scale,
    /// Logical size, from the compositor's configure.
    size: (u32, u32),
    configured: bool,
    /// A frame is out and not yet shown: the next waits for its callback.
    frame_pending: bool,
    /// Something changed while a frame was out.
    dirty: bool,
    /// A frame found every buffer held by the compositor: the next event
    /// (a buffer's release is one) tries again.
    missed: bool,
    painter: Painter,
    model: Model,
    /// The surface's shm buffers, each with what it lacks of the frame on
    /// screen.
    buffers: frame::Kept<Buffer>,
    shown: Option<Shown>,
    ground: Option<Ground>,
    queries: Scheduler<Answer>,
    debounce: Option<RegistrationToken>,
    /// The exit code, once the window is to close.
    exit: Option<i32>,
}

struct Pointer {
    seat: wl_seat::WlSeat,
    pointer: wl_pointer::WlPointer,
    shape: Option<WpCursorShapeDeviceV1>,
}

/// Runs the window until it closes, and returns the process's exit code.
pub fn run(model: Model, painter: Painter) -> Result<i32, String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("wayland: {e}"))?;
    let (globals, queue) =
        registry_queue_init::<App>(&conn).map_err(|e| format!("wayland: {e}"))?;
    let qh = queue.handle();
    let mut event_loop: EventLoop<'static, App> =
        EventLoop::try_new().map_err(|e| format!("event loop: {e}"))?;
    let handle = event_loop.handle();
    WaylandSource::new(conn.clone(), queue)
        .insert(handle.clone())
        .map_err(|e| format!("wayland source: {e}"))?;

    // The daemon's answers are futures (the backend's oneshot channels),
    // run on the loop as the GTK client runs them on glib's.
    let (executor, queries) =
        calloop::futures::executor::<Answer>().map_err(|e| format!("executor: {e}"))?;
    handle
        .insert_source(executor, |answer, _, app: &mut App| {
            if let Some((n, query, items)) = answer
                && app.model.results_for(n, query, items)
            {
                crate::bench::results_shown(app.model.edit.text());
                app.redraw();
            }
        })
        .map_err(|e| format!("executor: {e}"))?;

    let compositor =
        CompositorState::bind(&globals, &qh).map_err(|e| format!("wl_compositor: {e}"))?;
    let layer_shell = LayerShell::bind(&globals, &qh).map_err(|e| format!("layer shell: {e}"))?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| format!("wl_shm: {e}"))?;
    let fractional = Fractional::bind(&globals, &qh);
    let cursor_shape = CursorShapeManager::bind(&globals, &qh).ok();

    let surface = compositor.create_surface(&qh);
    let scaler = fractional.as_ref().map(|f| f.scaler(&surface, &qh));
    // No output: the compositor puts it on the focused one.
    let layer =
        layer_shell.create_layer_surface(&qh, surface, Layer::Overlay, Some(NAMESPACE), None);
    let appearance = &model.config.appearance;
    layer.set_anchor(Anchor::TOP);
    layer.set_margin(TOP_MARGIN, 0, 0, 0);
    layer.set_size(
        appearance.width.max(1) as u32,
        appearance.height.max(1) as u32,
    );
    layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    layer.commit();

    let board = Board::bind(&globals, &qh, handle.clone()).unwrap_or_else(|e| {
        log::warn!("no clipboard: {e}");
        Board::unbound(&qh, handle.clone())
    });
    let mut app = App {
        registry: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        pool: SlotPool::new(4096, &shm).map_err(|e| format!("shm pool: {e}"))?,
        shm,
        format: None,
        conn,
        qh,
        handle,
        keyboards: Vec::new(),
        mods: Modifiers::default(),
        pointers: Vec::new(),
        cursor_shape,
        touches: Vec::new(),
        gesture: Gesture::default(),
        input: Input::default(),
        board,
        layer,
        scaler,
        scale: Scale::ONE,
        size: (0, 0),
        configured: false,
        frame_pending: false,
        dirty: false,
        missed: false,
        painter,
        model,
        buffers: frame::Kept::default(),
        shown: None,
        ground: None,
        queries,
        debounce: None,
        exit: None,
    };
    // The first results go out with the first frame, while the compositor
    // answers the surface's first commit.
    app.model.initial_search();
    crate::bench::results_shown("");

    while app.exit.is_none() {
        event_loop
            .dispatch(None, &mut app)
            .map_err(|e| format!("event loop: {e}"))?;
        // No frame callback is out for a missed frame, so nothing else
        // would paint it before the next input.
        if std::mem::take(&mut app.missed) {
            app.redraw();
        }
    }
    // The surface goes with the process; what is queued goes first.
    let _ = app.conn.flush();
    Ok(app.exit.unwrap_or(0))
}

impl App {
    fn redraw(&mut self) {
        if !self.configured || self.size.0 == 0 || self.size.1 == 0 {
            return;
        }
        if self.frame_pending {
            self.dirty = true;
            return;
        }
        let size = self.scale.buffer_size(self.size);
        let (w, h) = (size.0 as f32, size.1 as f32);
        let rows = draw::Layout::of(self.scale.factor(), (w, h)).rows;
        self.model.keep_selected_in_view(rows);
        let look = self.model.look();
        let bands = self.damage(&look, size);
        if !bands.is_none() {
            self.present(bands, look, size);
        }
    }

    /// What changed since the frame on screen: the bands of the parts that
    /// differ, each a region of whole rows, kept apart where that is cheaper
    /// than one region over them all; everything at the first frame, at a
    /// new size or scale, and on every frame when the bench asks for full
    /// repaints.
    fn damage(&self, look: &Look, (w, h): (u32, u32)) -> Bands {
        let shown = self.shown.as_ref().filter(|shown| {
            shown.size == (w, h) && shown.scale == self.scale && !crate::bench::full_repaint()
        });
        let Some(shown) = shown else {
            return Bands::FULL;
        };
        let s = self.scale.factor();
        let l = draw::Layout::of(s, (w as f32, h as f32));
        let reach = draw::REACH * s;
        // The panel's corners are painted whole: tiny-skia cuts a curve at
        // the canvas's edge, and a corner cut at a band's edge comes out a
        // shade off the one around it.
        let radius = self.model.config.appearance.border_radius as f32 * s;
        let corners = l.corner_rows(radius, s, h);
        // A row's own fills and text stay inside it, and a band reaching
        // into its neighbour would cut the neighbour's rounded fill: rows go
        // without the reach.
        let reach_of = |part| match part {
            Part::Row(_) => 0.0,
            _ => reach,
        };
        let mut bands = Bands::NONE;
        for (y0, y1) in look
            .changed(&shown.look)
            .filter_map(|part| Some((l.of_part(part)?, reach_of(part))))
            .map(|(r, reach)| whole_corners(band(r, reach, h), corners, h))
        {
            bands.add(Region {
                x: 0,
                y: y0,
                width: w,
                height: y1.saturating_sub(y0),
            });
        }
        bands
    }

    /// Paints what `bands` and the buffer it goes into lack, each band from
    /// the empty panel's rows (or from nothing, with the panel painted, when
    /// the bench asks), and commits the buffer. A frame that does not go out
    /// leaves the next to repaint whole.
    fn present(&mut self, bands: Bands, look: Look, (w, h): (u32, u32)) {
        let format = *self
            .format
            .get_or_insert_with(|| owlkit::frame::format(self.shm.formats()));
        let pool = &mut self.pool;
        let mut make_failed = false;
        let slot = self.buffers.take(
            w,
            h,
            |b| !b.slot().has_active_buffers(),
            || match pool.create_buffer(w as i32, h as i32, w as i32 * 4, format) {
                Ok((buffer, _)) => Some(buffer),
                Err(e) => {
                    log::warn!("no shm buffer for {w}x{h}: {e}");
                    make_failed = true;
                    None
                }
            },
        );
        let Some(slot) = slot else {
            self.shown = None;
            // All buffers held: a release wakes the loop, which retries. A
            // buffer that could not be made waits for the next input
            // instead of retrying (and warning) on every event.
            self.missed = !make_failed;
            return;
        };
        let repaint = self.buffers.repaint_bands(slot, bands);
        if repaint.is_none() {
            return;
        }
        let with_panel = crate::bench::full_repaint();
        if !with_panel && self.ground.as_ref().map(|g| g.key) != Some((w, h, self.scale)) {
            self.ground = Some(ground_of(&self.model, self.scale, (w, h)));
        }
        let buffer = self.buffers.buffer(slot);
        let Some(data) = buffer.canvas(&mut self.pool) else {
            self.shown = None;
            return;
        };
        let (painter, model, s) = (&mut self.painter, &mut self.model, self.scale.factor());
        for region in repaint.regions(w, h) {
            // The ground is whole rows; owlry's regions are too.
            let ground = (self.ground.as_ref()).filter(|_| !with_panel && region.width == w);
            let painted = frame::paint_region(data, w, h, format, region, |canvas| {
                if let Some(g) = ground {
                    g.fill(canvas.pixmap.data_mut(), region.y, w as usize * 4);
                }
                draw::frame(
                    canvas,
                    painter,
                    model,
                    s,
                    (w as f32, h as f32),
                    ground.is_none(),
                );
            });
            if painted.is_none() {
                self.shown = None;
                return;
            }
        }
        let surface = self.layer.wl_surface();
        if buffer.attach_to(surface).is_err() {
            self.shown = None;
            return;
        }
        scale::apply(surface, self.scaler.as_ref(), self.scale, self.size);
        for region in repaint.regions(w, h) {
            surface.damage_buffer(
                region.x as i32,
                region.y as i32,
                region.width as i32,
                region.height as i32,
            );
        }
        surface.frame(&self.qh, FrameCallbackData(surface.clone()));
        self.layer.commit();
        self.frame_pending = true;
        self.buffers.shown_bands(slot, bands);
        self.shown = Some(Shown {
            look,
            size: (w, h),
            scale: self.scale,
        });
        if crate::bench::should_exit_after_paint() {
            let _ = self.conn.flush();
            std::process::exit(0);
        }
    }

    fn after(&mut self, after: After) {
        match after {
            After::Same => {}
            After::Redraw => self.redraw(),
            After::Search => {
                self.redraw();
                self.schedule_search();
            }
            After::Close(code) => self.exit = Some(code),
        }
    }

    /// Searches the field's text once no key came for [`DEBOUNCE`].
    fn schedule_search(&mut self) {
        if let Some(token) = self.debounce.take() {
            self.handle.remove(token);
        }
        let timer =
            self.handle
                .insert_source(Timer::from_duration(DEBOUNCE), |_, _, app: &mut App| {
                    app.debounce = None;
                    app.search();
                    TimeoutAction::Drop
                });
        match timer {
            Ok(token) => self.debounce = Some(token),
            Err(e) => log::warn!("no debounce timer: {e}"),
        }
    }

    fn search(&mut self) {
        let n = self.model.next_search();
        let (query, tag) = self.model.parsed_query();
        let m = &self.model;
        let rx = m.backend.borrow().query_async(
            &query,
            m.config.general.max_results,
            &m.filter,
            &m.config,
            tag.as_deref(),
        );
        match rx {
            Some(rx) => {
                let ask = async move { rx.await.ok().map(|r| (n, query, r.items)) };
                if let Err(e) = self.queries.schedule(ask) {
                    log::warn!("query not scheduled: {e}");
                }
            }
            // The local backend (dmenu) answers in place.
            None => {
                self.model.search_now();
                crate::bench::results_shown(self.model.edit.text());
                self.redraw();
            }
        }
    }

    /// Where the frame's parts are, in buffer pixels.
    fn layout(&self) -> draw::Layout {
        let (w, h) = self.scale.buffer_size(self.size);
        draw::Layout::of(self.scale.factor(), (w as f32, h as f32))
    }

    /// The pointer moved or left: the row under it shows it.
    fn pointed(&mut self) {
        let s = self.scale.factor();
        let row = (self.input.pointer).and_then(|at| self.layout().row_at(at, s));
        let after = self.model.point_at(row);
        self.after(after);
    }

    /// Left clicks: a tab goes on or off, a row is taken.
    fn clicked(&mut self) {
        let (layout, s) = (self.layout(), self.scale.factor());
        for click in std::mem::take(&mut self.input.clicks) {
            if self.exit.is_some() {
                return;
            }
            let tab = self
                .painter
                .tabs
                .iter()
                .position(|t| t.contains(click.x, click.y));
            let after = match (tab, layout.row_at((click.x, click.y), s)) {
                (Some(i), _) => self.model.key(Cmd::Toggle(i)).0,
                (None, Some(row)) => self.model.click(row),
                (None, None) => After::Same,
            };
            self.after(after);
        }
    }

    /// A scroll over the list moves it by whole rows; the rest of a row
    /// waits for the next scroll. A scroll elsewhere is dropped.
    fn scrolled(&mut self) {
        let (layout, s) = (self.layout(), self.scale.factor());
        let at = self.input.scroll_at.take().or(self.input.pointer);
        if !at.is_some_and(|(x, y)| layout.list.contains(x, y)) {
            self.input.wheel = 0.0;
            return;
        }
        let row = draw::ROW * s;
        let rows = (self.input.wheel / row).trunc();
        self.input.wheel -= rows * row;
        let after = self.model.scroll(rows as isize, layout.rows);
        self.after(after);
    }

    fn key(&mut self, event: KeyEvent) {
        // Keys queued behind the one that closed the window (two quick
        // Enters in one dispatch) must not act again.
        if self.exit.is_some() {
            return;
        }
        if let Some(cmd) = cmd_of(event, &self.mods) {
            let (after, asked) = self.model.key(cmd);
            clipboard::request(self, asked);
            self.after(after);
        }
    }
}

/// The empty panel of a frame `(w, h)` at `scale`, painted once.
fn ground_of(model: &Model, scale: Scale, (w, h): (u32, u32)) -> Ground {
    let s = scale.factor();
    let radius = model.config.appearance.border_radius as f32 * s;
    let split = draw::Layout::of(s, (w as f32, h as f32)).corner_rows(radius, s, h);
    Ground::paint((w, h), scale, split, |canvas| {
        draw::panel(canvas, model, s, (w as f32, h as f32))
    })
}

/// The rows of a frame `h` pixels tall that `r` covers, with `reach` more
/// on each side, in whole pixels.
fn band(r: Rect, reach: f32, h: u32) -> (u32, u32) {
    let y0 = ((r.y - reach).floor().max(0.0) as u32).min(h);
    let y1 = ((r.y + r.height + reach).ceil().max(0.0) as u32).min(h);
    (y0, y1.max(y0))
}

/// `b` grown to the frame's edge where it reaches into the rows above `top`
/// or below `bottom`.
fn whole_corners((y0, y1): (u32, u32), (top, bottom): (u32, u32), h: u32) -> (u32, u32) {
    (
        if y0 < top { 0 } else { y0 },
        if y1 > bottom { h } else { y1 },
    )
}

/// A key press as the model's command: the field's keys, as owlkit's
/// [`Key::of`] reads them (the editing keys with any modifier, Ctrl+A/C/X/V
/// on any layout, the Copy, Cut and Paste keys, and text without a chord),
/// edit; Ctrl+1..9 toggles a tab; the other chords do nothing; Tab cycles;
/// the rest navigate. Right without Ctrl or Shift opens a result's actions,
/// as in the GTK client; with them it moves the field's caret.
fn cmd_of(e: KeyEvent, mods: &Modifiers) -> Option<Cmd> {
    let (ctrl, shift) = (mods.ctrl, mods.shift);
    match owlkit::wl::key(&e, mods) {
        // The list's keys, not the field's.
        None | Some(Key::Up | Key::Down | Key::Enter | Key::Escape) => {}
        Some(Key::Right) if !(ctrl || shift) => {}
        Some(key) => {
            return Some(Cmd::Edit(Press {
                mods: Mods::from(mods),
                ..Press::from(key)
            }));
        }
    }
    if ctrl {
        let (one, raw) = (Keysym::_1.raw(), e.keysym.raw());
        return (one..=Keysym::_9.raw())
            .contains(&raw)
            .then(|| Cmd::Toggle((raw - one) as usize));
    }
    Some(match e.keysym {
        Keysym::Escape => Cmd::Escape,
        Keysym::Return | Keysym::KP_Enter => Cmd::Enter { shift },
        Keysym::Up | Keysym::KP_Up => Cmd::Up,
        Keysym::Down | Keysym::KP_Down => Cmd::Down,
        Keysym::Right | Keysym::KP_Right => Cmd::Right,
        Keysym::Tab => Cmd::Cycle(!shift),
        Keysym::ISO_Left_Tab => Cmd::Cycle(false),
        _ => return None,
    })
}

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        factor: i32,
    ) {
        // Only where the compositor scales by whole numbers.
        if self.scaler.is_none() {
            self.scale = Scale::int(factor);
            self.redraw();
        }
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
        if std::mem::take(&mut self.dirty) {
            self.redraw();
        }
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl ScaleHandler for App {
    fn preferred_scale(&mut self, _: &wl_surface::WlSurface, scale: Scale) {
        if self.scale != scale {
            self.scale = scale;
            self.redraw();
        }
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        // The compositor closed the overlay: a cancel, unless a pick already
        // closed it.
        let code = self.model.cancel_code();
        self.exit.get_or_insert(code);
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let a = &self.model.config.appearance;
        let (w, h) = configure.new_size;
        self.size = (
            if w == 0 { a.width.max(1) as u32 } else { w },
            if h == 0 { a.height.max(1) as u32 } else { h },
        );
        self.configured = true;
        self.redraw();
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && !self.pointers.iter().any(|p| p.seat == seat) {
            match self.seat_state.get_pointer(qh, &seat) {
                Ok(pointer) => {
                    let shape =
                        (self.cursor_shape.as_ref()).map(|m| m.get_shape_device(&pointer, qh));
                    self.pointers.push(Pointer {
                        seat,
                        pointer,
                        shape,
                    });
                }
                Err(e) => log::warn!("no pointer: {e}"),
            }
            return;
        }
        if capability == Capability::Touch && !self.touches.iter().any(|(s, _)| *s == seat) {
            match self.seat_state.get_touch(qh, &seat) {
                Ok(touch) => self.touches.push((seat, touch)),
                Err(e) => log::warn!("no touch: {e}"),
            }
            return;
        }
        if capability != Capability::Keyboard || self.keyboards.iter().any(|(s, _)| *s == seat) {
            return;
        }
        // Held keys repeat on a loop timer at the rate the compositor gives
        // (as owlnc's keyboard); a v10 compositor's own repeat reaches
        // `repeat_key` instead.
        let keyboard = self.seat_state.get_keyboard_with_repeat(
            qh,
            &seat,
            None,
            self.handle.clone(),
            Box::new(|app, _, event| app.key(event)),
        );
        self.board.seat(&seat);
        match keyboard {
            Ok(keyboard) => self.keyboards.push((seat, keyboard)),
            Err(e) => log::warn!("no keyboard: {e}"),
        }
    }
    fn remove_capability(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        // Not `release()` and drop: with sctk 0.21.1's key repeat, the last
        // handle would go while calloop reads the compositor's delete_id,
        // and removing the repeat timer there panics. owlkit drops it after.
        if capability == Capability::Keyboard
            && let Some(i) = self.keyboards.iter().position(|(s, _)| *s == seat)
        {
            owlkit::wl::release_keyboard(self.keyboards.swap_remove(i).1, conn, qh);
        }
        if capability == Capability::Pointer
            && let Some(i) = self.pointers.iter().position(|p| p.seat == seat)
        {
            let gone = self.pointers.swap_remove(i);
            if let Some(shape) = gone.shape {
                shape.destroy();
            }
            gone.pointer.release();
        }
        if capability == Capability::Touch
            && let Some(i) = self.touches.iter().position(|(s, _)| *s == seat)
        {
            self.gesture.cancel();
            self.touches.swap_remove(i).1.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
    }
    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.board.serial = serial;
        self.key(event);
    }
    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.key(event);
    }
    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
        self.mods = modifiers;
    }
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            if self.exit.is_some() {
                return;
            }
            if &event.surface != self.layer.wl_surface() {
                continue;
            }
            // The compositor leaves the cursor as the last surface set it.
            if let PointerEventKind::Enter { serial } = event.kind
                && let Some(shape) = (self.pointers.iter())
                    .find(|p| &p.pointer == pointer)
                    .and_then(|p| p.shape.as_ref())
            {
                shape.set_shape(serial, Shape::Default);
            }
            match owlkit::wl::pointer(&mut self.input, event, self.scale.factor()) {
                Pointed::Moved | Pointed::Left => self.pointed(),
                Pointed::Clicked => self.clicked(),
                Pointed::Scrolled => self.scrolled(),
                _ => {}
            }
        }
    }
}

impl TouchHandler for App {
    fn down(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: u32,
        _: u32,
        surface: wl_surface::WlSurface,
        id: i32,
        at: (f64, f64),
    ) {
        if &surface == self.layer.wl_surface() {
            owlkit::wl::touch_down(&mut self.input, &mut self.gesture, id, (), at);
        }
    }
    fn up(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        serial: u32,
        _: u32,
        id: i32,
    ) {
        let s = self.scale.factor();
        if owlkit::wl::touch_up(&mut self.input, &mut self.gesture, id, serial, s)
            == Pointed::Clicked
        {
            self.clicked();
        }
    }
    fn motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: u32,
        id: i32,
        at: (f64, f64),
    ) {
        let s = self.scale.factor();
        if owlkit::wl::touch_motion(&mut self.input, &mut self.gesture, id, at, s)
            == Pointed::Scrolled
        {
            self.scrolled();
        }
    }
    fn shape(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: i32,
        _: f64,
        _: f64,
    ) {
    }
    fn orientation(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: i32,
        _: f64,
    ) {
    }
    fn cancel(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch) {
        self.gesture.cancel();
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

impl ClipboardHandler for App {
    fn board(&mut self) -> &mut Board<App> {
        &mut self.board
    }
    fn pasted(&mut self, text: String) {
        let after = self.model.paste(&text);
        self.after(after);
    }
    fn clipboard_failed(&mut self, e: clipboard::Error) {
        log::warn!("clipboard: {e}");
    }
}
owlkit::delegate_clipboard!(App);

delegate_dispatch2!(App);
delegate_registry!(App);
owlkit::delegate_scale!(App);

#[cfg(test)]
mod tests {
    use super::*;
    use owlkit::tiny_skia::Pixmap;

    fn press(keysym: Keysym, utf8: Option<&str>) -> KeyEvent {
        KeyEvent {
            time: 0,
            raw_code: 0,
            keysym,
            utf8: utf8.map(Into::into),
        }
    }

    #[test]
    fn bands_cover_whole_pixels() {
        let r = Rect {
            x: 0.0,
            y: 10.4,
            width: 5.0,
            height: 4.2,
        };
        assert_eq!(band(r, 2.0, 100), (8, 17));
        assert_eq!(band(r, 20.0, 16), (0, 16), "clamped to the frame");
        assert_eq!(whole_corners((26, 60), (30, 600), 650), (0, 60));
        assert_eq!(whole_corners((40, 60), (30, 600), 650), (40, 60));
        assert_eq!(whole_corners((590, 610), (30, 600), 650), (590, 650));
    }

    #[test]
    fn ground_rows_are_the_painted_panel() {
        use owlkit::tiny_skia::Color;
        for (s, radius) in [(1.0, 12.0), (1.5, 18.0), (2.0, 0.0)] {
            let (w, h) = ((850.0 * s) as u32, (650.0 * s) as u32);
            let l = draw::Layout::of(s, (w as f32, h as f32));
            let mut pixmap = Pixmap::new(w, h).unwrap();
            let mut canvas = Canvas::over(pixmap.data_mut(), w, h, 0, 0).unwrap();
            let fill = Color::from_rgba8(30, 30, 40, 242);
            let edge = (Color::from_rgba8(200, 100, 200, 153), s);
            draw::panel_shape(&mut canvas, l.panel, radius, fill, edge);
            let stride = w as usize * 4;
            let split = l.corner_rows(radius, s, h);
            let ground = Ground::paint((w, h), Scale::ONE, split, |c| {
                draw::panel_shape(c, l.panel, radius, fill, edge)
            });
            let mut rows = vec![0u8; pixmap.data().len()];
            ground.fill(&mut rows, 0, stride);
            assert!(rows == pixmap.data(), "whole frame at scale {s}");
            // A band from the middle starts at its own row.
            let (y0, y1) = (h / 3, h / 2);
            let mut band = vec![0u8; (y1 - y0) as usize * stride];
            ground.fill(&mut band, y0, stride);
            assert!(band == pixmap.data()[y0 as usize * stride..y1 as usize * stride]);
        }
    }

    #[test]
    fn keys_map_as_the_gtk_client_reads_them() {
        let none = Modifiers::default();
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::default()
        };
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        assert_eq!(
            cmd_of(press(Keysym::_3, Some("3")), &ctrl),
            Some(Cmd::Toggle(2))
        );
        assert_eq!(
            cmd_of(press(Keysym::q, Some("q")), &ctrl),
            None,
            "other chords do nothing"
        );
        let with = |key: Key, ctrl: bool, shift: bool| {
            Some(Cmd::Edit(Press {
                mods: Mods { ctrl, shift },
                ..Press::from(key)
            }))
        };
        assert_eq!(
            cmd_of(press(Keysym::a, Some("a")), &ctrl),
            with(Key::SelectAll, true, false)
        );
        assert_eq!(
            cmd_of(
                press(Keysym::V, Some("V")),
                &Modifiers {
                    shift: true,
                    ..ctrl
                }
            ),
            with(Key::Paste, true, true)
        );
        assert_eq!(
            cmd_of(press(Keysym::Left, None), &shift),
            with(Key::Left, false, true)
        );
        assert_eq!(
            cmd_of(press(Keysym::Right, None), &none),
            Some(Cmd::Right),
            "plain Right is the actions'"
        );
        assert_eq!(
            cmd_of(press(Keysym::Right, None), &ctrl),
            with(Key::Right, true, false)
        );
        assert_eq!(
            cmd_of(press(Keysym::Tab, None), &none),
            Some(Cmd::Cycle(true))
        );
        assert_eq!(
            cmd_of(press(Keysym::Tab, None), &shift),
            Some(Cmd::Cycle(false))
        );
        assert_eq!(
            cmd_of(press(Keysym::Return, None), &shift),
            Some(Cmd::Enter { shift: true })
        );
        assert_eq!(
            cmd_of(press(Keysym::a, Some("a")), &none),
            Some(Cmd::Edit(Press::from(Key::Text("a".into()))))
        );
        assert_eq!(cmd_of(press(Keysym::F5, None), &none), None);
    }

    #[test]
    fn ctrl_c_copies_on_a_cyrillic_layout() {
        // The C key (evdev 46) types Cyrillic_es there, not c.
        let es = KeyEvent {
            raw_code: 46,
            ..press(Keysym::Cyrillic_es, Some("с"))
        };
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::default()
        };
        assert_eq!(
            cmd_of(es.clone(), &ctrl),
            Some(Cmd::Edit(Press {
                mods: Mods {
                    ctrl: true,
                    shift: false
                },
                ..Press::from(Key::Copy)
            }))
        );
        assert_eq!(
            cmd_of(es, &Modifiers::default()),
            Some(Cmd::Edit(Press::from(Key::Text("с".into())))),
            "without Ctrl it types"
        );
    }
}
