//! Pictures in the terminal: what was attached to a prompt and what a tool
//! handed over, drawn with the terminal's own graphics (kitty, sixel,
//! iTerm2) where it has them and with half blocks where it has not.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use base64::Engine;
use ratatui::Frame;
use ratatui::layout::{Rect, Size};
use ratatui_image::picker::Picker;
use ratatui_image::protocol::Protocol;
use ratatui_image::{Image as Widget, Resize};
use sqwrt_llm::Image;

/// As many encoded pictures are kept as a long session shows at a time.
const KEPT: usize = 64;

/// The cells a thumbnail may take, in a tool's card and above the prompt.
pub const CARD: Size = Size { width: 32, height: 8 };
pub const ATTACHED: Size = Size { width: 10, height: 3 };

/// A picture encoded for the terminal, or None when it could not be read.
type Drawn = Option<Rc<Protocol>>;

pub struct Pictures {
    picker: Picker,
    /// By what the picture is, the cells it was fit into, and whether it
    /// was let grow to fill them.
    drawn: RefCell<HashMap<(u64, Size, bool), Drawn>>,
}

impl Pictures {
    /// Ask the terminal what graphics it has and how big its cells are.
    /// It answers on stdin, so this is done before keys are read from it.
    pub fn of_terminal() -> Self {
        Self::with(Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks()))
    }

    /// Half blocks, which every terminal draws.
    pub fn plain() -> Self {
        Self::with(Picker::halfblocks())
    }

    fn with(picker: Picker) -> Self {
        Self { picker, drawn: RefCell::new(HashMap::new()) }
    }

    /// `image` fit into `room` cells, ready to draw. A small one stays
    /// small unless it is let `grow`.
    fn fit(&self, image: &Image, room: Size, grow: bool) -> Drawn {
        // The whole of it is megabytes; its length and its ends tell it apart.
        let data = image.data.as_bytes();
        let mut hash = DefaultHasher::new();
        (data.len(), &data[..data.len().min(512)], &data[data.len().saturating_sub(512)..]).hash(&mut hash);
        let key = (hash.finish(), room, grow);
        let mut drawn = self.drawn.borrow_mut();
        if let Some(known) = drawn.get(&key) {
            return known.clone();
        }
        if drawn.len() >= KEPT {
            drawn.clear();
        }
        let encoded = base64::engine::general_purpose::STANDARD
            .decode(data)
            .ok()
            .and_then(|bytes| image::load_from_memory(&bytes).ok())
            .and_then(|decoded| self.picker.new_protocol(decoded, room, if grow { Resize::Scale(None) } else { Resize::Fit(None) }).ok())
            .map(Rc::new);
        drawn.insert(key, encoded.clone());
        encoded
    }

    /// The cells `image` takes when fit into `room`; nothing when it
    /// cannot be read.
    pub fn size(&self, image: &Image, room: Size, grow: bool) -> Size {
        self.fit(image, room, grow).map_or(Size::ZERO, |p| p.size())
    }

    /// Draw `image` at the top left of `area`, as big as fits in it.
    pub fn draw(&self, f: &mut Frame, image: &Image, area: Rect, grow: bool) {
        if let Some(picture) = self.fit(image, area.as_size(), grow) {
            let size = picture.size();
            let at = Rect { width: size.width.min(area.width), height: size.height.min(area.height), ..area };
            f.render_widget(Widget::new(&picture), at);
        }
    }
}
