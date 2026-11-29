//! Seeing and operating the desktop: a screenshot the model looks at, the
//! windows on it, and a pointer and keyboard it can use.
//!
//! [`Desktop`] is what a compositor has to offer for that; [`detect`] picks
//! the implementation for the session sqwrt runs in. The two tools in
//! [`tools`] put it in the model's hands. Everything the model is told and
//! everything it says is in the pixels of the screenshot it was shown: the
//! screenshot is scaled down to a size models read well, and [`View`] maps
//! its pixels to the compositor's own coordinates and back.

mod hyprland;
pub mod tools;

use std::sync::Arc;

use futures::future::BoxFuture;

pub use hyprland::Hyprland;

/// The longest side of a screenshot handed to the model. Larger ones are
/// scaled down by the APIs anyway, and then the model's coordinates would
/// be in pixels sqwrt never saw.
pub const MAX_SIDE: f64 = 1280.0;

/// How a screenshot's pixels lie on the desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    /// The desktop coordinates of the screenshot's top left corner.
    pub origin: (f64, f64),
    /// Screenshot pixels per desktop unit.
    pub factor: f64,
    /// The screenshot's size in its own pixels.
    pub size: (u32, u32),
}

impl View {
    /// The view of a desktop spanning `width` × `height` units from `origin`.
    pub fn of(origin: (f64, f64), width: f64, height: f64) -> Self {
        let factor = (MAX_SIDE / width.max(height)).min(1.0);
        Self { origin, factor, size: ((width * factor).round() as u32, (height * factor).round() as u32) }
    }

    /// A point of the screenshot, on the desktop.
    pub fn to_desktop(&self, x: f64, y: f64) -> (i32, i32) {
        ((self.origin.0 + x / self.factor).round() as i32, (self.origin.1 + y / self.factor).round() as i32)
    }

    /// A point of the desktop, on the screenshot.
    pub fn to_shot(&self, x: f64, y: f64) -> (i32, i32) {
        (((x - self.origin.0) * self.factor).round() as i32, ((y - self.origin.1) * self.factor).round() as i32)
    }

    /// Whether a point of the screenshot is on it.
    pub fn holds(&self, x: f64, y: f64) -> bool {
        x >= 0.0 && y >= 0.0 && x < self.size.0 as f64 && y < self.size.1 as f64
    }
}

/// A picture of the desktop.
#[derive(Debug, Clone)]
pub struct Shot {
    /// The picture's bytes, in a format models take.
    pub picture: Vec<u8>,
    pub view: View,
}

/// A window, placed in desktop coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    /// What [`Desktop::focus`] takes.
    pub id: String,
    pub app: String,
    pub title: String,
    pub at: (f64, f64),
    pub size: (f64, f64),
    pub focused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
}

/// What a compositor lets sqwrt see and do. Positions are desktop
/// coordinates; the tools convert from and to the screenshot's.
pub trait Desktop: Send + Sync {
    /// How a screenshot taken now would lie on the desktop.
    fn view(&self) -> BoxFuture<'_, Result<View, String>>;
    fn screenshot(&self) -> BoxFuture<'_, Result<Shot, String>>;
    /// The windows that can be seen, the focused one marked.
    fn windows(&self) -> BoxFuture<'_, Result<Vec<Window>, String>>;
    /// Where the pointer is.
    fn pointer(&self) -> BoxFuture<'_, Result<(f64, f64), String>>;
    fn move_to(&self, x: i32, y: i32) -> BoxFuture<'_, Result<(), String>>;
    /// Press and release `button` where the pointer is, `times` in a row.
    fn click(&self, button: Button, times: u8) -> BoxFuture<'_, Result<(), String>>;
    /// Turn the wheel where the pointer is: `down` notches, negative for up.
    fn scroll(&self, down: i32) -> BoxFuture<'_, Result<(), String>>;
    fn type_text<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Result<(), String>>;
    /// Press a key with modifiers held, as `ctrl+shift+t` or `Return`.
    fn key<'a>(&'a self, combo: &'a str) -> BoxFuture<'a, Result<(), String>>;
    fn focus<'a>(&'a self, window: &'a str) -> BoxFuture<'a, Result<(), String>>;
}

/// The desktop of the session sqwrt runs in, when sqwrt knows how to
/// operate it; else what is missing.
pub fn detect() -> Result<Arc<dyn Desktop>, String> {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        return Ok(Arc::new(Hyprland::new()?));
    }
    Err("sqwrt can operate the desktop under Hyprland only, for now".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_maps_the_shot_onto_the_desktop_and_back() {
        // Full HD is scaled to 1280 wide; a point keeps its place.
        let view = View::of((0.0, 0.0), 1920.0, 1080.0);
        assert_eq!(view.size, (1280, 720));
        assert_eq!(view.to_desktop(640.0, 360.0), (960, 540));
        assert_eq!(view.to_shot(960.0, 540.0), (640, 360));
        assert!(view.holds(1279.0, 719.0) && !view.holds(1280.0, 10.0) && !view.holds(-1.0, 5.0));

        // A monitor to the left of the first puts the origin below zero.
        let wide = View::of((-1920.0, 0.0), 3840.0, 1080.0);
        assert_eq!(wide.size, (1280, 360));
        assert_eq!(wide.to_desktop(0.0, 0.0), (-1920, 0));
        assert_eq!(wide.to_shot(0.0, 540.0), (640, 180));

        // A small desktop is not blown up.
        let small = View::of((0.0, 0.0), 800.0, 600.0);
        assert_eq!((small.factor, small.size), (1.0, (800, 600)));
    }
}
