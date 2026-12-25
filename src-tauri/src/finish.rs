//! What happens when a batch conversion or a mixdown is done: a sound, its folder opens, the
//! computer goes to sleep. Sleep comes after a countdown the user can stop, and only when
//! everything worked out and nothing new has begun.

use serde::Serialize;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Seconds until the computer sleeps, or null when it no longer will.
pub const EVENT: &str = "sleep:countdown";
/// The computer refused to sleep.
pub const FAILED: &str = "sleep:failed";
const COUNTDOWN: u32 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WhenFinished {
    pub sound: bool,
    pub open_folder: bool,
    pub sleep: bool,
}

impl WhenFinished {
    pub fn from_prefs(prefs: &Map<String, Value>) -> Self {
        let on = |key: &str| prefs.get(key).and_then(Value::as_bool).unwrap_or(false);
        WhenFinished { sound: on("finish_sound"), open_folder: on("finish_open_folder"), sleep: on("finish_sleep") }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Deserialize)]
pub struct Tally {
    pub done: u32,
    pub failed: u32,
    pub cancelled: bool,
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Plan {
    pub sound: bool,
    pub open_folder: bool,
    pub sleep: bool,
}

/// Decides what to do. Work the user cancelled ends quietly.
pub fn plan(want: WhenFinished, t: Tally) -> Plan {
    Plan {
        sound: want.sound && !t.cancelled && t.done + t.failed > 0,
        open_folder: want.open_folder && !t.cancelled && t.done > 0,
        sleep: want.sleep && !t.cancelled && t.done > 0 && t.failed == 0,
    }
}

/// The countdown. Each start and stop raises the number, so that a countdown
/// that was replaced or stopped cannot come to its end.
pub struct Countdown {
    current: Mutex<u64>,
    second: Duration,
    sleep: fn() -> std::io::Result<()>,
}

/// Does nothing to the computer; `main` puts in the real thing.
impl Default for Countdown {
    fn default() -> Self {
        Countdown::new(Duration::from_secs(1), || Ok(()))
    }
}

impl Countdown {
    pub fn new(second: Duration, sleep: fn() -> std::io::Result<()>) -> Self {
        Countdown { current: Mutex::new(0), second, sleep }
    }

    fn next(&self) -> u64 {
        let mut n = self.current.lock().unwrap_or_else(|e| e.into_inner());
        *n += 1;
        *n
    }

    fn is(&self, own: u64) -> bool {
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) == own
    }
}

/// Stops the countdown: the user said so, or there is something new to do.
pub fn stop<R: Runtime>(app: &AppHandle<R>) {
    app.state::<Countdown>().next();
    let _ = app.emit(EVENT, None::<u32>);
}

/// Counts down and puts the computer to sleep, unless `stop` comes first.
pub fn start<R: Runtime>(app: &AppHandle<R>) {
    let app = app.clone();
    let own = app.state::<Countdown>().next();
    tauri::async_runtime::spawn(async move {
        let c = app.state::<Countdown>();
        for left in (1..=COUNTDOWN).rev() {
            if !c.is(own) {
                return;
            }
            let _ = app.emit(EVENT, Some(left));
            tokio::time::sleep(c.second).await;
        }
        if !c.is(own) {
            return;
        }
        let _ = app.emit(EVENT, None::<u32>);
        if let Ok(Err(e)) = tauri::async_runtime::spawn_blocking(c.sleep).await {
            let _ = app.emit(FAILED, e.to_string());
        }
    });
}

/// Opens the file manager: at a file, or in a folder.
pub fn show(path: &Path) {
    let folder = if path.is_dir() { path } else { path.parent().unwrap_or(path) };
    let run = |program: &str, args: &[&std::ffi::OsStr]| {
        let mut c = Command::new(program);
        c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        without_own_libraries(&mut c);
        c.status().is_ok_and(|s| s.success())
    };
    let shown = if cfg!(target_os = "macos") {
        run("/usr/bin/open", &if path.is_dir() { vec![path.as_os_str()] } else { vec!["-R".as_ref(), path.as_os_str()] })
    } else if cfg!(windows) {
        run("explorer", &[folder.as_os_str()]) || true // it exits with 1 even on success
    } else {
        run("xdg-open", &[folder.as_os_str()])
    };
    if !shown {
        eprintln!("could not open {}", folder.display());
    }
}

/// An AppImage points library and data paths at its own files, which other programs must not use.
fn without_own_libraries(cmd: &mut Command) {
    let Some(own) = std::env::var_os("APPDIR").filter(|d| cfg!(target_os = "linux") && !d.is_empty()) else { return };
    for (key, value) in std::env::vars_os() {
        let all: Vec<PathBuf> = std::env::split_paths(&value).collect();
        let kept: Vec<&PathBuf> = all.iter().filter(|p| !p.starts_with(&own)).collect();
        if kept.len() == all.len() {
            continue;
        }
        match std::env::join_paths(kept) {
            Ok(v) if !v.is_empty() => cmd.env(&key, v),
            _ => cmd.env_remove(&key),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const ALL: WhenFinished = WhenFinished { sound: true, open_folder: true, sleep: true };

    fn tally(done: u32, failed: u32, cancelled: bool) -> Tally {
        Tally { done, failed, cancelled }
    }

    #[test]
    fn sleep_needs_work_without_failures_that_was_not_cancelled() {
        assert_eq!(plan(ALL, tally(3, 0, false)), Plan { sound: true, open_folder: true, sleep: true });
        assert_eq!(plan(ALL, tally(3, 1, false)), Plan { sound: true, open_folder: true, sleep: false });
        assert_eq!(plan(ALL, tally(0, 1, false)), Plan { sound: true, ..Plan::default() });
        assert_eq!(plan(ALL, tally(3, 0, true)), Plan::default());
        assert_eq!(plan(ALL, tally(0, 0, false)), Plan::default());
        assert_eq!(plan(WhenFinished::default(), tally(3, 0, false)), Plan::default());
    }

    #[test]
    fn everything_is_off_until_it_is_turned_on() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(WhenFinished::from_prefs(&crate::prefs::load(tmp.path())), WhenFinished::default());
        let mut update = Map::new();
        for key in ["finish_sound", "finish_open_folder", "finish_sleep"] {
            update.insert(key.into(), true.into());
        }
        crate::prefs::save(tmp.path(), &update).unwrap();
        assert_eq!(WhenFinished::from_prefs(&crate::prefs::load(tmp.path())), ALL);
    }

    #[test]
    fn the_countdown_ends_in_sleep_only_if_nothing_stops_it() {
        static SLEPT: AtomicUsize = AtomicUsize::new(0);
        let count = || {
            SLEPT.fetch_add(1, Ordering::SeqCst);
            Ok(())
        };
        let app = tauri::test::mock_builder()
            .manage(Countdown::new(Duration::from_millis(10), count))
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let h = app.handle();
        let rest = |ms| std::thread::sleep(Duration::from_millis(ms));
        let slept = || SLEPT.load(Ordering::SeqCst);
        start(h);
        rest(50);
        stop(h);
        rest(900);
        assert_eq!(slept(), 0, "stopped");
        start(h);
        start(h);
        rest(1500);
        assert_eq!(slept(), 1, "once, even if two pieces of work end");
    }
}
