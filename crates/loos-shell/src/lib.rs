//! LoOS desktop shell, being ported from C (`src/shell`) module by module.
//! Phase 1: geometry, colors, themes, the software rasterizer primitives and damage tracking.
//! Phase 2: the outline rasteriser, font engine and text layout/rendering.
//! [`ffi`] exports them under the exact C names and layouts of `src/shell/shell.h`.
#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

pub mod apphost;
pub mod appicon;
pub mod applets;
pub mod apps;
pub mod backend;
pub mod backend_mem;
pub mod center;
pub mod bands;
pub mod bar;
pub mod clipboard;
pub mod compositor;
pub mod config;
pub mod dash;
pub mod deskicons;
pub mod desktop;
pub mod draw;
pub mod ffi;
pub mod font;
pub mod image;
pub mod filemgr;
pub mod fmpane;
/// Generated Inter outline tables and the `loos_font_*` C statics.
pub mod font_data;
/// Generated Adwaita Mono outline table.
pub mod font_mono;
pub mod frost;
pub mod gfx;
pub mod hosted;
pub mod installer;
pub mod recovery;
pub mod inventory;
pub mod keysheet;
pub mod launcher;
pub mod look;
pub mod looks_ui;
pub mod media;
pub mod menu;
pub mod notify;
pub mod openwith;
pub mod perms;
pub mod place;
pub mod popups;
pub mod preview;
pub mod pkgd;
pub mod quick;
pub mod raster;
pub mod session;
pub mod settings;
pub mod shortcuts;
pub mod snaplayouts;
pub mod stage;
pub mod switcher;
pub mod taskbar;
pub mod taskmon;
pub mod text;
pub mod theme;
pub mod ui;
pub mod util;
pub mod wallart;
pub mod web;
pub mod work;
pub mod wm;

pub use draw::{Canvas, Damage, Rect, Theme};

/// Serializes tests that exercise the single-threaded shell statics (raster scratch, glyph cache).
#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
