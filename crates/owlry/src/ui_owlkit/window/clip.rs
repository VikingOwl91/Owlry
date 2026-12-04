//! The clipboard: what the search field's Copy, Cut and Paste ask of the
//! window (owlkit's text field binds no clipboard; its app does).

use smithay_client_toolkit::data_device_manager::DataDeviceManagerState;
use smithay_client_toolkit::data_device_manager::ReadPipe;
use smithay_client_toolkit::data_device_manager::data_device::DataDevice;
use smithay_client_toolkit::data_device_manager::data_source::CopyPasteSource;
use smithay_client_toolkit::reexports::client::globals::GlobalList;
use wayland_client::QueueHandle;
use wayland_client::protocol::{wl_data_source::WlDataSource, wl_seat::WlSeat};

use super::App;

/// The text types offered and read, the one preferred first.
const MIMES: [&str; 3] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"];

/// Where a paste's text comes from.
pub enum Selection {
    /// This window holds the clipboard: its own text.
    Own(String),
    /// Another client's, to read from this pipe.
    Pipe(ReadPipe),
    None,
}

pub struct Clipboard {
    /// None when the compositor has no wl_data_device_manager.
    manager: Option<DataDeviceManagerState>,
    device: Option<DataDevice>,
    /// What this window put on the clipboard, while it holds it.
    owned: Option<(CopyPasteSource, String)>,
    /// The last key press's serial: setting the selection needs one.
    pub serial: u32,
}

impl Clipboard {
    pub fn bind(globals: &GlobalList, qh: &QueueHandle<App>) -> Clipboard {
        let manager = DataDeviceManagerState::bind(globals, qh)
            .map_err(|e| log::warn!("no clipboard: {e}"))
            .ok();
        Clipboard {
            manager,
            device: None,
            owned: None,
            serial: 0,
        }
    }

    /// The seat whose keyboard the window reads.
    pub fn seat(&mut self, qh: &QueueHandle<App>, seat: &WlSeat) {
        if let (None, Some(m)) = (&self.device, &self.manager) {
            self.device = Some(m.get_data_device(qh, seat));
        }
    }

    /// Puts `text` on the clipboard.
    pub fn copy(&mut self, qh: &QueueHandle<App>, text: String) {
        let (Some(m), Some(device)) = (&self.manager, &self.device) else {
            return;
        };
        let source = m.create_copy_paste_source(qh, MIMES);
        source.set_selection(device, self.serial);
        self.owned = Some((source, text));
    }

    /// The text to send for `source`, if it is this window's.
    pub fn text_for(&self, source: &WlDataSource) -> Option<&str> {
        let (own, text) = self.owned.as_ref()?;
        (own.inner() == source).then_some(text)
    }

    /// Another client took the clipboard: `source` is done.
    pub fn cancelled(&mut self, source: &WlDataSource) {
        if self.text_for(source).is_some() {
            self.owned = None;
        }
    }

    /// What a paste reads.
    pub fn selection(&self) -> Selection {
        if let Some((_, text)) = &self.owned {
            return Selection::Own(text.clone());
        }
        let Some(offer) = self
            .device
            .as_ref()
            .and_then(|d| d.data().selection_offer())
        else {
            return Selection::None;
        };
        let Some(mime) = offer.with_mime_types(pick) else {
            return Selection::None;
        };
        match offer.receive(mime) {
            Ok(pipe) => Selection::Pipe(pipe),
            Err(e) => {
                log::warn!("clipboard: {e}");
                Selection::None
            }
        }
    }
}

/// The text type to read an offer of `mimes` as: the first of [`MIMES`]
/// offered.
fn pick(mimes: &[String]) -> Option<String> {
    MIMES
        .iter()
        .find(|m| mimes.iter().any(|o| o == *m))
        .map(|m| m.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_preferred_text_type() {
        let offered = |m: &[&str]| m.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            pick(&offered(&[
                "text/html",
                "text/plain",
                "text/plain;charset=utf-8"
            ])),
            Some("text/plain;charset=utf-8".into())
        );
        assert_eq!(pick(&offered(&["UTF8_STRING"])), Some("UTF8_STRING".into()));
        assert_eq!(pick(&offered(&["image/png"])), None);
    }
}
