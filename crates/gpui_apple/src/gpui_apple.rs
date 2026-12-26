#![cfg(target_os = "macos")]
//! Shared Apple platform support for GPUI.
//!
//! This crate contains the Metal renderer and GPU resource management shared
//! by GPUI's Apple platform backends.
#![allow(deprecated, reason = "`cocoa` is deprecated in favor of `objc2`")]

mod metal_atlas;
pub mod metal_renderer;
