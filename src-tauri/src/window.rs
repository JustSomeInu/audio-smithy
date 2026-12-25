//! Brings the window back where it was. `tauri-plugin-window-state` saves and
//! restores it; this makes sure beforehand that what was saved can still be seen,
//! for example after a screen was unplugged.

use serde_json::Value;
use tauri::plugin::{Builder, TauriPlugin};
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_window_state::StateFlags;

const FILE: &str = ".window-state.json";
/// How much of the top edge must be on a screen, so that the window can be moved.
const GRIP: (i64, i64) = (120, 30);

#[derive(Debug, Clone, Copy, PartialEq)]
struct Rect {
    x: i64,
    y: i64,
    w: i64,
    h: i64,
}

#[derive(Debug, Clone, Copy)]
struct Screen {
    /// Without panels and menu bars, in physical pixels.
    area: Rect,
    scale: f64,
}

/// Where a window saved as `r` can go. `min` is in logical pixels; the first
/// screen is the main one.
fn visible(r: Rect, min: (f64, f64), screens: &[Screen]) -> Rect {
    let grip = |s: &&Screen| {
        let a = s.area;
        let across = (r.x + r.w).min(a.x + a.w) - r.x.max(a.x);
        across >= GRIP.0 && r.y >= a.y && r.y + GRIP.1 <= a.y + a.h
    };
    let on = screens.iter().find(grip);
    let Some(s) = on.or(screens.first()) else { return r };
    let size = |len: i64, min: f64, screen: i64| len.min(screen).max((min * s.scale).round() as i64);
    let (w, h) = (size(r.w, min.0, s.area.w), size(r.h, min.1, s.area.h));
    if on.is_some() {
        return Rect { w, h, ..r };
    }
    Rect { x: s.area.x + ((s.area.w - w) / 2).max(0), y: s.area.y + ((s.area.h - h) / 2).max(0), w, h }
}

/// Corrects one saved window. Returns whether anything changed.
fn tidy(state: &mut Value, min: (f64, f64), screens: &[Screen]) -> bool {
    let maximized = state["maximized"].as_bool().unwrap_or(false);
    // The plugin puts a maximized window back where it was before that.
    let (x, y) = if maximized { ("prev_x", "prev_y") } else { ("x", "y") };
    let get = |k: &str| state[k].as_i64();
    let (Some(rx), Some(ry), Some(w), Some(h)) = (get(x), get(y), get("width"), get("height")) else { return false };
    let was = Rect { x: rx, y: ry, w, h };
    let now = visible(was, min, screens);
    for (k, v) in [(x, now.x), (y, now.y), ("width", now.w), ("height", now.h)] {
        state[k] = v.into();
    }
    was != now
}

fn tidy_file<R: Runtime>(app: &AppHandle<R>) -> Option<()> {
    let path = app.path().app_config_dir().ok()?.join(FILE);
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    let main = app.primary_monitor().ok().flatten();
    let screens: Vec<Screen> = main
        .into_iter()
        .chain(app.available_monitors().ok()?)
        .map(|m| {
            let a = m.work_area();
            let area = Rect {
                x: a.position.x.into(),
                y: a.position.y.into(),
                w: a.size.width.into(),
                h: a.size.height.into(),
            };
            Screen { area, scale: m.scale_factor() }
        })
        .collect();
    let mut changed = false;
    for w in &app.config().app.windows {
        let min = (w.min_width.unwrap_or(0.0), w.min_height.unwrap_or(0.0));
        if let Some(state) = saved.get_mut(&w.label) {
            changed |= tidy(state, min, &screens);
        }
    }
    if changed {
        std::fs::write(path, serde_json::to_vec_pretty(&saved).ok()?).ok()?;
    }
    Some(())
}

/// Register right before `state()`.
pub fn check_saved<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("window-check")
        .setup(|app, _| {
            let _ = tidy_file(app);
            Ok(())
        })
        .build()
}

/// Size, position and maximized, not whether the window was hidden or full screen.
pub fn state<R: Runtime>() -> TauriPlugin<R> {
    tauri_plugin_window_state::Builder::new()
        .with_state_flags(StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED)
        .build()
}

/// Shows the window, which starts hidden so that it does not jump into place.
pub fn show<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
    }
}

/// Brings the running window to the front.
pub fn to_front<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: (f64, f64) = (900.0, 600.0);

    fn r(x: i64, y: i64, w: i64, h: i64) -> Rect {
        Rect { x, y, w, h }
    }
    fn screen(area: Rect, scale: f64) -> Screen {
        Screen { area, scale }
    }

    #[test]
    fn a_window_that_can_be_seen_stays_where_it_was() {
        let two = [screen(r(0, 0, 1920, 1080), 1.0), screen(r(-2560, 0, 2560, 1440), 1.0)];
        for w in [r(100, 80, 1200, 800), r(-2000, 200, 1400, 900), r(1700, 500, 1200, 800)] {
            assert_eq!(visible(w, MIN, &two), w);
        }
    }

    #[test]
    fn a_window_from_a_missing_screen_comes_back_in_the_middle_of_the_main_one() {
        let one = [screen(r(0, 25, 1920, 1055), 1.0)];
        let centred = r(360, 152, 1200, 800);
        // Beside it, a sliver of it, title bar above the screen, below it.
        for (x, y) in [(-2000, 200), (1900, 200), (100, -500), (100, 1070)] {
            assert_eq!(visible(r(x, y, 1200, 800), MIN, &one), centred, "{x} {y}");
        }
    }

    #[test]
    fn size_stays_between_the_minimum_and_the_screen() {
        let one = [screen(r(0, 0, 1920, 1080), 1.0)];
        assert_eq!(visible(r(0, 0, 300, 200), MIN, &one), r(0, 0, 900, 600));
        assert_eq!(visible(r(0, 0, 5000, 3000), MIN, &one), r(0, 0, 1920, 1080));
        let sharp = [screen(r(0, 0, 3840, 2160), 2.0)];
        assert_eq!(visible(r(0, 0, 900, 600), MIN, &sharp), r(0, 0, 1800, 1200), "minimum is in logical pixels");
        let small = [screen(r(0, 0, 800, 500), 1.0)];
        assert_eq!(visible(r(3000, 0, 1200, 800), MIN, &small), r(0, 0, 900, 600));
        assert_eq!(visible(r(5, 5, 10, 10), MIN, &[]), r(5, 5, 10, 10), "no screen known: leave it to the system");
    }

    #[test]
    fn a_maximized_window_is_checked_by_where_it_was_before() {
        let one = [screen(r(0, 0, 1920, 1080), 1.0)];
        let mut s = serde_json::json!({"width": 1000, "height": 700, "x": 0, "y": 0, "prev_x": 4000, "prev_y": 50, "maximized": true, "visible": true});
        assert!(tidy(&mut s, MIN, &one));
        assert_eq!((s["prev_x"].as_i64(), s["x"].as_i64()), (Some(460), Some(0)));
        assert!(!tidy(&mut s, MIN, &one), "nothing left to do");
        assert!(!tidy(&mut serde_json::json!({}), MIN, &one));
    }
}
