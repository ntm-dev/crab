#![cfg(target_os = "macos")]
//! macOS platform implementation for GPUI.
//!
//! macOS screens have a y axis that goes up from the bottom of the screen and
//! an origin at the bottom left of the main display.

mod dispatcher;
mod display;
mod display_link;
mod events;
mod keyboard;
mod pasteboard;
mod system_notifications;

use gpui_apple::metal_renderer as renderer;

pub mod metal_renderer {
    pub use gpui_apple::metal_renderer::{PathRasterizationVertex, PathSprite, SurfaceBounds};

    #[cfg(any(test, feature = "bench-support", feature = "test-support"))]
    pub use gpui_apple::metal_renderer::MetalHeadlessRenderer;
}

#[cfg(feature = "font-kit")]
mod open_type;

#[cfg(feature = "font-kit")]
mod text_system;

mod platform;
mod window;
mod window_appearance;

use objc2::{encode::Encode, runtime::AnyObject};
use std::ffi::CStr;

pub(crate) use dispatcher::*;
pub(crate) use display::*;
pub(crate) use display_link::*;
pub(crate) use keyboard::*;
pub(crate) use platform::*;
pub(crate) use window::*;

#[cfg(feature = "font-kit")]
pub(crate) use text_system::*;

pub use platform::MacPlatform;

/// The instance variable `name` of an object whose class is built in this crate.
///
/// # Safety
///
/// The variable must have been added to the class as a `T`, and the usual aliasing rules apply to
/// what is done with the pointer.
unsafe fn instance_variable<T: Encode>(object: &AnyObject, name: &CStr) -> *mut T {
    let class = object.class();
    let variable = class
        .instance_variable(name)
        .unwrap_or_else(|| panic!("{class} has no instance variable {name:?}"));
    unsafe { variable.load_ptr::<T>(object) }
}
