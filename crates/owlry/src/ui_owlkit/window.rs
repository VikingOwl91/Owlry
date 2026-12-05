//! The Wayland side of the owlkit client: one wlr-layer-shell surface on
//! the overlay layer, anchored top with the GTK client's size and margin,
//! holding the keyboard exclusively. Frames are painted on the CPU into
//! wl_shm, one out at a time. The window setup follows owlpolkit's
//! `src/window.rs`.

use std::io::{Read, Write};
use std::time::Duration;

use owlkit::Rect;
use owlkit::canvas::{Canvas, swap_red_blue};
use owlkit::scale::{self, Fractional, Scale, ScaleHandler, Scaler};
use owlkit::tiny_skia::Pixmap;
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, FrameCallbackData};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::futures::Scheduler;
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::{self, EventLoop, LoopHandle, RegistrationToken};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{
    KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers,
};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_dispatch2, delegate_registry, registry_handlers};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, QueueHandle};

use super::draw::{self, Painter};
use super::model::{After, Clip, Cmd, Look, Model};
use crate::providers::LaunchItem;
use owlkit::kit::{Key, Mods, Press};

mod clip;

use clip::{Clipboard, Selection};
use smithay_client_toolkit::data_device_manager::WritePipe;
use smithay_client_toolkit::data_device_manager::data_device::DataDeviceHandler;
use smithay_client_toolkit::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use smithay_client_toolkit::data_device_manager::data_source::DataSourceHandler;
use wayland_client::protocol::wl_data_device::WlDataDevice;
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::wl_data_source::WlDataSource;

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
        split: (u32, u32),
        key: (u32, u32, Scale),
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
            key,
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

/// Whether the bench asked for every frame painted from nothing: then the
/// panel is painted too, so the pixel check compares the kept rows with a
/// panel actually painted.
fn paint_panel_always() -> bool {
    #[cfg(feature = "bench-exit")]
    return crate::bench::full_repaint();
    #[cfg(not(feature = "bench-exit"))]
    false
}

/// The last frame painted, kept so the next repaints only what changed.
struct Kept {
    pixmap: Pixmap,
    scale: Scale,
    look: Look,
}

/// A finished daemon query: the field's text it was for, and its results.
type Answer = Option<(String, Vec<LaunchItem>)>;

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
    clip: Clipboard,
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
    painter: Painter,
    model: Model,
    kept: Option<Kept>,
    ground: Option<Ground>,
    queries: Scheduler<Answer>,
    debounce: Option<RegistrationToken>,
    /// The exit code, once the window is to close.
    exit: Option<i32>,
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
            if let Some((raw, items)) = answer
                && app.model.results_for(&raw, items)
            {
                #[cfg(feature = "bench-exit")]
                crate::bench::results_shown(&raw);
                app.redraw();
            }
        })
        .map_err(|e| format!("executor: {e}"))?;

    let compositor =
        CompositorState::bind(&globals, &qh).map_err(|e| format!("wl_compositor: {e}"))?;
    let layer_shell = LayerShell::bind(&globals, &qh).map_err(|e| format!("layer shell: {e}"))?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| format!("wl_shm: {e}"))?;
    let fractional = Fractional::bind(&globals, &qh);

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

    let clip = Clipboard::bind(&globals, &qh);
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
        clip,
        layer,
        scaler,
        scale: Scale::ONE,
        size: (0, 0),
        configured: false,
        frame_pending: false,
        dirty: false,
        painter,
        model,
        kept: None,
        ground: None,
        queries,
        debounce: None,
        exit: None,
    };
    // The first results go out with the first frame, while the compositor
    // answers the surface's first commit.
    app.model.initial_search();
    #[cfg(feature = "bench-exit")]
    crate::bench::results_shown("");

    while app.exit.is_none() {
        event_loop
            .dispatch(None, &mut app)
            .map_err(|e| format!("event loop: {e}"))?;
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
        let (w, h) = self.scale.buffer_size(self.size);
        let s = self.scale.factor();
        let look = self.model.look();
        #[cfg(feature = "bench-exit")]
        if crate::bench::full_repaint() {
            self.kept = None;
        }
        // All of a new size or scale; else the bands of the parts that changed.
        let bands = match &self.kept {
            Some(k) if (k.pixmap.width(), k.pixmap.height()) == (w, h) && k.scale == self.scale => {
                let l = draw::Layout::of(s, (w as f32, h as f32));
                let reach = draw::REACH * s;
                // The panel's corners are painted whole: tiny-skia cuts a
                // curve at the canvas's edge, and a corner cut at a band's
                // edge comes out a shade off the one around it.
                let radius = self.model.config.appearance.border_radius as f32 * s;
                let corners = l.corner_rows(radius, s, h);
                let parts = look.changed(&k.look);
                merge(
                    parts
                        .into_iter()
                        .map(|part| whole_corners(band(l.of_part(part), reach, h), corners, h))
                        .collect(),
                )
            }
            _ => {
                let Some(pixmap) = Pixmap::new(w, h) else {
                    return;
                };
                self.kept = Some(Kept {
                    pixmap,
                    scale: self.scale,
                    look: look.clone(),
                });
                vec![(0, h)]
            }
        };
        if bands.is_empty() {
            return;
        }
        let format = *self
            .format
            .get_or_insert_with(|| owlkit::frame::format(self.shm.formats()));
        let Ok((buffer, data)) = self
            .pool
            .create_buffer(w as i32, h as i32, w as i32 * 4, format)
        else {
            log::warn!("no shm buffer for {w}x{h}");
            // What changed never went out: the next frame starts over.
            self.kept = None;
            return;
        };
        let Some(kept) = self.kept.as_mut() else {
            return;
        };
        let stride = w as usize * 4;
        let ground = if paint_panel_always() {
            None
        } else {
            if self.ground.as_ref().map(|g| g.key) != Some((w, h, self.scale)) {
                self.ground = ground_of(&self.model, self.scale, (w, h));
            }
            self.ground.as_ref()
        };
        for &(y0, y1) in &bands {
            let rows = &mut kept.pixmap.data_mut()[y0 as usize * stride..y1 as usize * stride];
            match ground {
                Some(g) => g.fill(rows, y0, stride),
                None => rows.fill(0),
            }
            if let Some(mut canvas) = Canvas::over(rows, w, y1 - y0, 0, y0 as i32) {
                draw::frame(
                    &mut canvas,
                    &mut self.painter,
                    &mut self.model,
                    s,
                    (w as f32, h as f32),
                    ground.is_none(),
                );
            }
        }
        kept.look = look;
        // A slot holds an older frame: the whole kept frame goes in.
        let frame = kept.pixmap.data();
        let Some(data) = data.get_mut(..frame.len()) else {
            self.kept = None;
            return;
        };
        data.copy_from_slice(frame);
        if format == wl_shm::Format::Argb8888 {
            swap_red_blue(data);
        }
        let surface = self.layer.wl_surface();
        scale::apply(surface, self.scaler.as_ref(), self.scale, self.size);
        for &(y0, y1) in &bands {
            surface.damage_buffer(0, y0 as i32, w as i32, (y1 - y0) as i32);
        }
        if buffer.attach_to(surface).is_ok() {
            surface.frame(&self.qh, FrameCallbackData(surface.clone()));
            self.layer.commit();
            self.frame_pending = true;
            #[cfg(feature = "bench-exit")]
            if crate::bench::should_exit_after_paint() {
                let _ = self.conn.flush();
                std::process::exit(0);
            }
        } else {
            self.kept = None;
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
        let raw = self.model.edit.text().to_owned();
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
                let ask = async move { rx.await.ok().map(|r| (raw, r.items)) };
                if let Err(e) = self.queries.schedule(ask) {
                    log::warn!("query not scheduled: {e}");
                }
            }
            // The local backend (dmenu) answers in place.
            None => {
                self.model.search_now();
                #[cfg(feature = "bench-exit")]
                crate::bench::results_shown(&raw);
                self.redraw();
            }
        }
    }

    fn key(&mut self, event: KeyEvent) {
        if let Some(cmd) = cmd_of(&event, &self.mods) {
            let after = self.model.key(cmd);
            match self.model.clip.take() {
                Some(Clip::Copy(text)) => self.clip.copy(&self.qh, text),
                Some(Clip::Paste) => self.paste(),
                None => {}
            }
            self.after(after);
        }
    }

    /// Reads the clipboard into the field: at once when it is this
    /// window's, else from another client's pipe as it arrives.
    fn paste(&mut self) {
        let pipe = match self.clip.selection() {
            Selection::Own(text) => {
                let after = self.model.paste(&text);
                return self.after(after);
            }
            Selection::Pipe(pipe) => pipe,
            Selection::None => return,
        };
        let mut text = Vec::new();
        let read = self.handle.insert_source(pipe, move |_, file, app| {
            let mut chunk = [0u8; 4096];
            match (&**file).read(&mut chunk) {
                Ok(0) => {
                    let after = app.model.paste(&String::from_utf8_lossy(&text));
                    app.after(after);
                    calloop::PostAction::Remove
                }
                // One line goes into the field; a megabyte is plenty.
                Ok(n) if text.len() + n <= 1 << 20 => {
                    text.extend_from_slice(&chunk[..n]);
                    calloop::PostAction::Continue
                }
                Ok(_) => calloop::PostAction::Remove,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    calloop::PostAction::Continue
                }
                Err(e) => {
                    log::warn!("clipboard read: {e}");
                    calloop::PostAction::Remove
                }
            }
        });
        if let Err(e) = read {
            log::warn!("clipboard read: {e}");
        }
    }
}

/// The empty panel of a frame `(w, h)` at `scale`, painted once.
fn ground_of(model: &Model, scale: Scale, (w, h): (u32, u32)) -> Option<Ground> {
    let s = scale.factor();
    let radius = model.config.appearance.border_radius as f32 * s;
    let split = draw::Layout::of(s, (w as f32, h as f32)).corner_rows(radius, s, h);
    Some(Ground::paint((w, h), split, (w, h, scale), |canvas| {
        draw::panel(canvas, model, s, (w as f32, h as f32))
    }))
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

/// `bands` sorted, the ones that overlap or touch joined, the empty dropped.
fn merge(mut bands: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    bands.retain(|(y0, y1)| y1 > y0);
    bands.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(bands.len());
    for (y0, y1) in bands {
        match out.last_mut() {
            Some(last) if y0 <= last.1 => last.1 = last.1.max(y1),
            _ => out.push((y0, y1)),
        }
    }
    out
}

/// A key press as the model's command: the field's keys (with Ctrl and
/// Shift, Ctrl+A/C/X/V and the Copy, Cut and Paste keys) edit; Ctrl+1..9
/// toggles a tab; the other chords do nothing; Tab cycles; the rest
/// navigate. Right without Ctrl or Shift opens a result's actions, as in
/// the GTK client; with them it moves the field's caret.
fn cmd_of(e: &KeyEvent, mods: &Modifiers) -> Option<Cmd> {
    let (ctrl, shift) = (mods.ctrl, mods.shift);
    let field = match e.keysym {
        Keysym::BackSpace => Some(Key::Backspace),
        Keysym::Delete | Keysym::KP_Delete => Some(Key::Delete),
        Keysym::Left | Keysym::KP_Left => Some(Key::Left),
        Keysym::Right | Keysym::KP_Right if ctrl || shift => Some(Key::Right),
        Keysym::Home | Keysym::KP_Home => Some(Key::Home),
        Keysym::End | Keysym::KP_End => Some(Key::End),
        Keysym::XF86_Copy => Some(Key::Copy),
        Keysym::XF86_Cut => Some(Key::Cut),
        Keysym::XF86_Paste => Some(Key::Paste),
        Keysym::a | Keysym::A if ctrl => Some(Key::SelectAll),
        Keysym::c | Keysym::C if ctrl => Some(Key::Copy),
        Keysym::x | Keysym::X if ctrl => Some(Key::Cut),
        Keysym::v | Keysym::V if ctrl => Some(Key::Paste),
        _ => None,
    };
    if let Some(key) = field {
        return Some(Cmd::Edit(Press {
            mods: Mods { ctrl, shift },
            ..Press::from(key)
        }));
    }
    let raw = e.keysym.raw();
    if ctrl {
        return (0x31..=0x39)
            .contains(&raw)
            .then(|| Cmd::Toggle((raw - 0x31) as usize));
    }
    Some(match e.keysym {
        Keysym::Escape => Cmd::Escape,
        Keysym::Return | Keysym::KP_Enter => Cmd::Enter { shift },
        Keysym::Up | Keysym::KP_Up => Cmd::Up,
        Keysym::Down | Keysym::KP_Down => Cmd::Down,
        Keysym::Right | Keysym::KP_Right => Cmd::Right,
        Keysym::Tab => Cmd::Cycle(!shift),
        Keysym::ISO_Left_Tab => Cmd::Cycle(false),
        _ if mods.alt || mods.logo => return None,
        _ => match &e.utf8 {
            Some(t) if t.chars().any(|c| !c.is_control()) => {
                Cmd::Edit(Press::from(Key::Text(t.clone())))
            }
            _ => return None,
        },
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
        self.exit = Some(0);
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
        self.clip.seat(qh, &seat);
        match keyboard {
            Ok(keyboard) => self.keyboards.push((seat, keyboard)),
            Err(e) => log::warn!("no keyboard: {e}"),
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard
            && let Some(i) = self.keyboards.iter().position(|(s, _)| *s == seat)
        {
            self.keyboards.swap_remove(i).1.release();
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
        self.clip.serial = serial;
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

// The clipboard's own events; drag and drop is not taken.
impl DataDeviceHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataDevice,
        _: f64,
        _: f64,
        _: &wl_surface::WlSurface,
    ) {
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64) {}
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
}

impl DataOfferHandler for App {
    fn source_actions(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }
    fn selected_action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }
}

impl DataSourceHandler for App {
    fn accept_mime(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataSource,
        _: Option<String>,
    ) {
    }
    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &WlDataSource,
        _: String,
        mut fd: WritePipe,
    ) {
        // A few bytes of one line: the pipe takes them without blocking.
        if let Some(text) = self.clip.text_for(source)
            && let Err(e) = fd.write_all(text.as_bytes())
        {
            log::warn!("clipboard write: {e}");
        }
    }
    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        self.clip.cancelled(source);
    }
    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

delegate_dispatch2!(App);
delegate_registry!(App);
owlkit::delegate_scale!(App);

#[cfg(test)]
mod tests {
    use super::*;

    fn press(keysym: Keysym, utf8: Option<&str>) -> KeyEvent {
        KeyEvent {
            time: 0,
            raw_code: 0,
            keysym,
            utf8: utf8.map(Into::into),
        }
    }

    #[test]
    fn bands_cover_whole_pixels_and_join() {
        let r = Rect {
            x: 0.0,
            y: 10.4,
            width: 5.0,
            height: 4.2,
        };
        assert_eq!(band(r, 2.0, 100), (8, 17));
        assert_eq!(band(r, 20.0, 16), (0, 16), "clamped to the frame");
        assert_eq!(
            merge(vec![(30, 40), (5, 10), (10, 12), (35, 50), (60, 60)]),
            vec![(5, 12), (30, 50)]
        );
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
            let ground = Ground::paint((w, h), split, (w, h, Scale::ONE), |c| {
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
            cmd_of(&press(Keysym::_3, Some("3")), &ctrl),
            Some(Cmd::Toggle(2))
        );
        assert_eq!(
            cmd_of(&press(Keysym::q, Some("q")), &ctrl),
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
            cmd_of(&press(Keysym::a, Some("a")), &ctrl),
            with(Key::SelectAll, true, false)
        );
        assert_eq!(
            cmd_of(
                &press(Keysym::V, Some("V")),
                &Modifiers {
                    shift: true,
                    ..ctrl
                }
            ),
            with(Key::Paste, true, true)
        );
        assert_eq!(
            cmd_of(&press(Keysym::Left, None), &shift),
            with(Key::Left, false, true)
        );
        assert_eq!(
            cmd_of(&press(Keysym::Right, None), &none),
            Some(Cmd::Right),
            "plain Right is the actions'"
        );
        assert_eq!(
            cmd_of(&press(Keysym::Right, None), &ctrl),
            with(Key::Right, true, false)
        );
        assert_eq!(
            cmd_of(&press(Keysym::Tab, None), &none),
            Some(Cmd::Cycle(true))
        );
        assert_eq!(
            cmd_of(&press(Keysym::Tab, None), &shift),
            Some(Cmd::Cycle(false))
        );
        assert_eq!(
            cmd_of(&press(Keysym::Return, None), &shift),
            Some(Cmd::Enter { shift: true })
        );
        assert_eq!(
            cmd_of(&press(Keysym::a, Some("a")), &none),
            Some(Cmd::Edit(Press::from(Key::Text("a".into()))))
        );
        assert_eq!(cmd_of(&press(Keysym::F5, None), &none), None);
    }
}
