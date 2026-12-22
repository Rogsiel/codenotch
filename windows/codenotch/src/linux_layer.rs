//! The notch as a layer-shell surface, on the Wayland compositors that have the protocol
//! (Hyprland, Sway, niri, KDE; not GNOME).
//!
//! An ordinary window cannot place itself on Wayland, and as an XWayland window some compositors
//! (Hyprland) give it every click inside its transparent rectangle, whatever its input shape says. A
//! layer surface is anchored to a screen edge, is on every workspace and honours the input region.
//! The compositor keeps it clear of bars.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gtk::prelude::*;
use gtk_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use tauri::{Manager, WebviewWindow};

static ACTIVE: AtomicBool = AtomicBool::new(false);

const EDGES: [Edge; 4] = [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom];

/// Where a surface sits along its edge. A client is not told how much of the monitor bars take, so
/// it anchors to the nearer end: flush at either end is then exact, and the middle is the compositor's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Along {
    Centre,
    /// This far from the top or left end
    Start(i32),
    /// This far from the bottom or right end
    End(i32),
}

impl Along {
    /// The saved fraction, for a surface `len` long on a monitor `span` long
    pub fn of(ratio: f64, span: i32, len: i32) -> Self {
        let free = (span - len).max(0) as f64;
        if (ratio - 0.5).abs() < 1e-6 || free == 0.0 {
            Along::Centre
        } else if ratio < 0.5 {
            Along::Start((ratio * free).round() as i32)
        } else {
            Along::End(((1.0 - ratio) * free).round() as i32)
        }
    }

    /// Where the surface starts within a usable area `usable` long
    pub fn origin(self, usable: i32, len: i32) -> i32 {
        let free = (usable - len).max(0);
        match self {
            Along::Centre => free / 2,
            Along::Start(m) => m.clamp(0, free),
            Along::End(m) => free - m.clamp(0, free),
        }
    }

    /// `of` and `origin` run backwards: the fraction that puts the surface at `origin`
    pub fn ratio(origin: i32, usable: i32, span: i32, len: i32) -> f64 {
        let free = (span - len).max(0) as f64;
        let room = (usable - len).max(0);
        let origin = origin.clamp(0, room);
        if free == 0.0 || (origin - room / 2).abs() <= 1 {
            0.5
        } else if origin < room / 2 {
            origin as f64 / free
        } else {
            1.0 - (room - origin) as f64 / free
        }
    }

    /// For a surface `inner` long centred on one `outer` long placed here
    pub fn around(self, outer: i32, inner: i32) -> Self {
        let shift = (outer - inner) / 2;
        match self {
            Along::Centre => Along::Centre,
            Along::Start(m) => Along::Start((m + shift).max(0)),
            Along::End(m) => Along::End((m + shift).max(0)),
        }
    }
}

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

fn set_monitor(window: &gtk::ApplicationWindow, monitor: (i32, i32)) {
    // Just inside the corner: a point on a shared border can belong to the neighbour
    if let Some(m) = gtk::gdk::Display::default().and_then(|d| d.monitor_at_point(monitor.0 + 1, monitor.1 + 1)) {
        window.set_monitor(&m);
    }
}

/// Runs `f` on the main thread and waits for it. Not to be called from the main thread.
fn on_main<T: Send + 'static>(window: &WebviewWindow, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    window.app_handle().run_on_main_thread(move || drop(tx.send(f()))).ok()?;
    rx.recv_timeout(Duration::from_secs(1)).ok()
}

/// Stretches a window not yet shown, or covering another monitor, over the usable area of the
/// monitor at `monitor`, above everything and taking no input. Returns the size it was given, in
/// logical pixels. Blocks, so not for the main thread.
pub fn cover(window: &WebviewWindow, monitor: (i32, i32)) -> Option<(i32, i32)> {
    let w = window.clone();
    on_main(window, move || {
        let Ok(gtk_window) = w.gtk_window() else { return };
        if !gtk_window.is_layer_window() {
            if gtk_window.is_realized() {
                gtk_window.unrealize();
            }
            gtk_window.init_layer_shell();
            gtk_window.set_namespace("codenotch-carry");
            gtk_window.set_layer(Layer::Overlay);
            gtk_window.set_keyboard_mode(KeyboardMode::None);
            for edge in EDGES {
                gtk_window.set_anchor(edge, true);
            }
        }
        set_monitor(&gtk_window, monitor);
        // A window built unresizable insists on its own size over the compositor's, which is what
        // tells how much of the monitor the bars leave
        gtk_window.set_resizable(true);
        gtk_window.set_size_request(-1, -1);
    })?;
    window.show().ok()?;
    let w = window.clone();
    on_main(window, move || {
        if let Some(surface) = w.gtk_window().ok().and_then(|g| g.window()) {
            surface.input_shape_combine_region(&gtk::cairo::Region::create(), 0, 0);
        }
    })?;
    // The compositor's size arrives with the first configure: wait until it stops changing
    let mut last = (0, 0);
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(16));
        let w = window.clone();
        let size = on_main(window, move || w.gtk_window().map(|g| (g.allocated_width(), g.allocated_height())).unwrap_or((0, 0)))?;
        if size.0 > 1 && size == last {
            return Some(size);
        }
        last = size;
    }
    None
}

/// Anchors a layer surface `inset` in from one edge of the monitor at `monitor`, and `along` that
/// edge. All in logical pixels. Safe to call from any thread.
pub fn place(window: &WebviewWindow, monitor: (i32, i32), edge: &str, size: (i32, i32), inset: i32, along: Along) {
    let anchor = match edge {
        "left" => Edge::Left,
        "top" => Edge::Top,
        "bottom" => Edge::Bottom,
        _ => Edge::Right,
    };
    let window = window.clone();
    let _ = window.app_handle().clone().run_on_main_thread(move || {
        let Ok(gtk_window) = window.gtk_window() else { return };
        set_monitor(&gtk_window, monitor);
        let (start, end) = match anchor {
            Edge::Left | Edge::Right => (Edge::Top, Edge::Bottom),
            _ => (Edge::Left, Edge::Right),
        };
        let beside = match along {
            Along::Centre => None,
            Along::Start(m) => Some((start, m)),
            Along::End(m) => Some((end, m)),
        };
        for e in EDGES {
            let margin = if e == anchor { Some(inset) } else { beside.filter(|b| b.0 == e).map(|b| b.1) };
            gtk_window.set_anchor(e, margin.is_some());
            gtk_window.set_layer_shell_margin(e, margin.unwrap_or(0));
        }
        gtk_window.set_size_request(size.0, size.1);
        gtk_window.resize(size.0, size.1);
    });
}

#[cfg(test)]
mod tests {
    use super::Along;

    // A 1200 monitor with a 35 bar at the bottom, and the 650 long notch window
    const SPAN: i32 = 1200;
    const USABLE: i32 = 1165;
    const LEN: i32 = 650;

    #[test]
    fn a_dropped_place_comes_back_where_it_was_dropped() {
        for origin in [0, 1, 100, 250, 257, 300, 500, USABLE - LEN] {
            let ratio = Along::ratio(origin, USABLE, SPAN, LEN);
            let back = Along::of(ratio, SPAN, LEN).origin(USABLE, LEN);
            assert!((back - origin).abs() <= 1, "{origin} came back as {back} from {ratio}");
        }
    }

    #[test]
    fn the_ends_are_flush_and_the_default_is_centred() {
        assert_eq!(Along::of(0.0, SPAN, LEN), Along::Start(0));
        assert_eq!(Along::of(1.0, SPAN, LEN), Along::End(0));
        assert_eq!(Along::of(0.5, SPAN, LEN), Along::Centre);
    }

    #[test]
    fn a_window_as_long_as_the_screen_stays_centred() {
        assert_eq!(Along::of(0.0, LEN, LEN), Along::Centre);
        assert_eq!(Along::ratio(0, LEN, LEN, LEN), 0.5);
    }
}
