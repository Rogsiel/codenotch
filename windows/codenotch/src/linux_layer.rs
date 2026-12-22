//! The notch as a layer-shell surface, on the Wayland compositors that have the protocol
//! (Hyprland, Sway, niri, KDE; not GNOME).
//!
//! An ordinary window cannot place itself on Wayland, and as an XWayland window some compositors
//! (Hyprland) give it every click inside its transparent rectangle, whatever its input shape says. A
//! layer surface is anchored to a screen edge, is on every workspace and honours the input region.
//! The compositor centres it along its edge and keeps it clear of bars.

use std::sync::atomic::{AtomicBool, Ordering};

use gtk::prelude::*;
use gtk_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use tauri::{Manager, WebviewWindow};

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether the notch is a layer surface, so is placed with `place` rather than by coordinates
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Turns a window not yet shown into a layer surface. Main thread only. Does nothing, leaving the
/// window as it was, where the compositor or GTK backend has no layer shell.
pub fn install(window: &WebviewWindow) -> tauri::Result<()> {
    if !gtk_layer_shell::is_supported() {
        return Ok(());
    }
    let gtk_window = window.gtk_window()?;
    // The role has to be chosen before the window has a surface
    if gtk_window.is_realized() {
        gtk_window.unrealize();
    }
    gtk_window.init_layer_shell();
    gtk_window.set_namespace("codenotch");
    gtk_window.set_layer(Layer::Top);
    gtk_window.set_keyboard_mode(KeyboardMode::None);
    ACTIVE.store(true, Ordering::Relaxed);
    Ok(())
}

/// Anchors a layer surface `inset` in from one edge of the monitor at `monitor`. All in logical
/// pixels. Safe to call from any thread.
pub fn place(window: &WebviewWindow, monitor: (i32, i32), edge: &str, size: (i32, i32), inset: i32) {
    let anchor = match edge {
        "left" => Edge::Left,
        "top" => Edge::Top,
        "bottom" => Edge::Bottom,
        _ => Edge::Right,
    };
    let window = window.clone();
    let _ = window.app_handle().clone().run_on_main_thread(move || {
        let Ok(gtk_window) = window.gtk_window() else { return };
        // Just inside the corner: a point on a shared border can belong to the neighbour
        if let Some(m) = gtk::gdk::Display::default().and_then(|d| d.monitor_at_point(monitor.0 + 1, monitor.1 + 1)) {
            gtk_window.set_monitor(&m);
        }
        for e in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
            gtk_window.set_anchor(e, e == anchor);
            gtk_window.set_layer_shell_margin(e, if e == anchor { inset } else { 0 });
        }
        gtk_window.set_size_request(size.0, size.1);
        gtk_window.resize(size.0, size.1);
    });
}
