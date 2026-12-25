//! Files handed to the app: from the file manager ("Open with"), the command line, or a
//! second start. They wait here until the page asks for them, which then opens them like
//! dropped files. The page gets a name and an id, never a path.

use crate::batch::EXTENSIONS;
use crate::{finish, suite, window};
use serde::Serialize;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Something is waiting; the page fetches it with `take_opened`.
pub const EVENT: &str = "files:opened";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenedFile {
    pub id: String,
    pub name: String,
    #[serde(skip)]
    path: PathBuf,
}

#[derive(Default)]
struct Files {
    waiting: Vec<OpenedFile>,
    /// Told to the page, but not opened yet.
    given: Vec<OpenedFile>,
}

#[derive(Default)]
pub struct Opened(Mutex<Files>);

impl Opened {
    fn files(&self) -> std::sync::MutexGuard<'_, Files> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The files that came in since the last call.
    pub fn take(&self) -> Vec<OpenedFile> {
        let mut files = self.files();
        let new = std::mem::take(&mut files.waiting);
        files.given = new.clone(); // whatever the page left out before is no longer wanted
        new
    }

    /// Name and path behind an id from `take`, once.
    pub fn claim(&self, id: &str) -> Option<(String, PathBuf)> {
        let mut files = self.files();
        let i = files.given.iter().position(|f| f.id == id)?;
        let file = files.given.swap_remove(i);
        Some((file.name, file.path))
    }

    pub fn add(&self, paths: Vec<PathBuf>) -> bool {
        let found = !paths.is_empty();
        self.files().waiting.extend(paths.into_iter().map(|path| OpenedFile {
            id: uuid::Uuid::new_v4().simple().to_string(),
            name: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            path,
        }));
        found
    }
}

fn open<R: Runtime>(app: &AppHandle<R>, args: impl IntoIterator<Item = impl AsRef<OsStr>>, cwd: &Path) {
    if app.state::<Opened>().add(suite::files_from_args(args, cwd, EXTENSIONS)) {
        finish::stop(app); // the user is at the computer
        let _ = app.emit(EVENT, ());
    }
}

/// The command line this copy was started with.
pub fn first_copy<R: Runtime>(app: &AppHandle<R>) {
    open(app, std::env::args_os().skip(1), &std::env::current_dir().unwrap_or_default());
}

/// Another copy was started: this window takes over its files.
pub fn second_copy<R: Runtime>(app: &AppHandle<R>, args: &[String], cwd: &str) {
    open(app, args.iter().skip(1), Path::new(cwd));
    window::to_front(app);
}

/// Files that macOS hands over.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn urls<R: Runtime>(app: &AppHandle<R>, urls: Vec<tauri::Url>) {
    open(app, urls.iter().filter_map(|u| u.to_file_path().ok()), Path::new("/"));
    window::to_front(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_wait_until_the_page_asks_and_are_given_once() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["one.WAV", "two words.mp3", "notes.txt"] {
            std::fs::write(tmp.path().join(name), "x").unwrap();
        }
        let app = tauri::test::mock_builder()
            .manage(Opened::default())
            .manage(finish::Countdown::default())
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let cwd = tmp.path().to_str().unwrap();
        second_copy(app.handle(), &["app".into(), "one.WAV".into(), "notes.txt".into(), "gone.wav".into()], cwd);
        second_copy(app.handle(), &["app".into(), "two words.mp3".into()], cwd);

        let opened = app.state::<Opened>();
        let files = opened.take();
        assert_eq!(files.iter().map(|f| &*f.name).collect::<Vec<_>>(), ["one.WAV", "two words.mp3"]);
        assert_eq!(serde_json::to_value(&files[0]).unwrap().as_object().unwrap().len(), 2, "the page sees no path");
        assert_eq!(opened.claim(&files[1].id), Some(("two words.mp3".into(), tmp.path().join("two words.mp3"))));
        assert_eq!(opened.claim(&files[1].id), None);
        assert_eq!(opened.take(), []);
        assert_eq!(opened.claim(&files[0].id), None);
    }

    #[test]
    fn open_with_is_offered_for_audio_only() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let types = conf["bundle"]["fileAssociations"].as_array().unwrap();
        assert!(types.iter().all(|t| t["rank"] == "Alternate" && t["role"] == "Editor"));
        let mut offered: Vec<&str> =
            types.iter().flat_map(|t| t["ext"].as_array().unwrap()).filter_map(|e| e.as_str()).collect();
        // Films open too, but belong to other programs.
        let mut audio: Vec<&str> = EXTENSIONS.to_vec();
        audio.retain(|e| !["mp4", "webm", "mkv", "mov"].contains(e));
        offered.sort_unstable();
        audio.sort_unstable();
        assert_eq!(offered, audio);
    }
}
