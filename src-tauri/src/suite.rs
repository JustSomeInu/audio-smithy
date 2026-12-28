//! What the apps of the suite share: finding each other to hand over files,
//! reading files from the command line, and putting the computer to sleep.
//!
//! Every app leaves a small note about itself in a common folder each time it
//! starts, so others can offer it and Smithy Hub finds it. Keep this file the same
//! in every app.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

/// Folder inside the user's config directory that holds the notes.
pub const DIR: &str = "forge-suite";

/// The file in it that holds the language for all apps, chosen in Smithy Hub.
const LANGUAGE: &str = "language";

/// The app that installs and updates the others.
pub const HUB: &str = "smithy-hub";

/// The note one app leaves for the others.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub name: String,
    /// The program, or the `.app` bundle on macOS.
    pub path: PathBuf,
    /// Lower-case extensions without the dot, or "*" for all files and folders.
    #[serde(default)]
    pub opens: Vec<String>,
    /// Empty in notes of older versions.
    #[serde(default)]
    pub version: String,
}

/// Write this app's note. `dir` is `<config dir>/forge-suite`.
pub fn register(dir: &Path, id: &str, name: &str, version: &str, opens: &[&str]) -> io::Result<()> {
    let entry = Entry {
        id: id.into(),
        name: name.into(),
        path: own_path()?,
        opens: opens.iter().map(|e| e.to_lowercase()).collect(),
        version: version.into(),
    };
    write_entry(dir, &entry)
}

pub fn write_entry(dir: &Path, entry: &Entry) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{}.{}.tmp", entry.id, std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(entry)?)?;
    std::fs::rename(&tmp, dir.join(format!("{}.json", entry.id)))
}

/// Every app that left a note and is still there.
pub fn installed(dir: &Path) -> Vec<Entry> {
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut found: Vec<Entry> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .filter_map(|p| {
            let entry: Entry = serde_json::from_slice(&std::fs::read(&p).ok()?).ok()?;
            (p.file_stem()?.to_str()? == entry.id).then_some(entry)
        })
        .filter(|e| e.path.is_absolute() && e.path.exists())
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// The language chosen for all apps, "en" or "de". `None` follows the system.
/// A language chosen in an app itself goes before it.
pub fn language(dir: &Path) -> Option<&'static str> {
    let text = std::fs::read_to_string(dir.join(LANGUAGE)).ok()?;
    ["en", "de"].into_iter().find(|l| *l == text.trim())
}

pub fn set_language(dir: &Path, language: Option<&str>) -> io::Result<()> {
    let file = dir.join(LANGUAGE);
    let Some(language) = language else {
        return match std::fs::remove_file(file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    };
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{LANGUAGE}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, language)?;
    std::fs::rename(&tmp, file)
}

/// Tells a page that language before its own scripts run.
pub fn language_script(dir: Option<PathBuf>) -> String {
    let language = dir.and_then(|d| language(&d)).unwrap_or_default();
    format!("window.SMITHY_LANGUAGE = \"{language}\";")
}

/// Installed apps, other than `own_id`, that open every one of `files`.
pub fn targets(dir: &Path, own_id: &str, files: &[PathBuf]) -> Vec<Entry> {
    let mut found = installed(dir);
    found.retain(|e| e.id != own_id && !files.is_empty() && files.iter().all(|f| opens(f, &e.opens)));
    found
}

/// Start the app `id`. A running copy of it comes to the front.
pub fn start(dir: &Path, id: &str) -> io::Result<()> {
    let app = installed(dir).into_iter().find(|e| e.id == id).ok_or(io::ErrorKind::NotFound)?;
    launch(&app.path, &[])
}

fn opens<S: AsRef<str>>(file: &Path, extensions: &[S]) -> bool {
    if extensions.iter().any(|x| x.as_ref() == "*") {
        return true;
    }
    if file.is_dir() {
        return false;
    }
    file.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| extensions.iter().any(|x| x.as_ref().eq_ignore_ascii_case(e)))
}

/// Open `files` in the app `id`. A running copy of it takes them over.
pub fn send(dir: &Path, own_id: &str, id: &str, files: &[PathBuf]) -> io::Result<()> {
    let target = targets(dir, own_id, files)
        .into_iter()
        .find(|e| e.id == id)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "That app was not found. Open it once, then try again."))?;
    if let Some(gone) = files.iter().find(|f| !f.exists()) {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("{} is no longer there.", gone.display())));
    }
    launch(&target.path, files)
}

/// Run the program or bundle at `path` with `files`.
pub fn launch(path: &Path, files: &[PathBuf]) -> io::Result<()> {
    let mut cmd = if cfg!(target_os = "macos") {
        let mut open = Command::new("/usr/bin/open");
        open.arg("-a").arg(path);
        open
    } else {
        Command::new(path)
    };
    cmd.args(files);
    own_libraries_out(&mut cmd);
    let mut child = cmd.spawn()?;
    // Collect the exit status, so no zombie process is left behind.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Files with one of `extensions` among command line arguments; with "*" all
/// files and folders. `args` leaves
/// out the program itself; relative names are resolved against `cwd`.
pub fn files_from_args<I, S>(args: I, cwd: &Path, extensions: &[&str]) -> Vec<PathBuf>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    args.into_iter()
        .map(|a| cwd.join(Path::new(a.as_ref())))
        .filter(|p| p.exists() && opens(p, extensions))
        .collect()
}

/// Where others find this app: the AppImage, the `.app` bundle or the program.
fn own_path() -> io::Result<PathBuf> {
    if let Some(image) = std::env::var_os("APPIMAGE").filter(|_| cfg!(target_os = "linux")) {
        return Ok(image.into());
    }
    let exe = std::env::current_exe()?;
    let bundle = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app"));
    Ok(match bundle {
        Some(app) if cfg!(target_os = "macos") => app.to_path_buf(),
        _ => exe,
    })
}

/// An AppImage points library and data paths at its own files. Another program
/// started from it must not inherit those.
pub fn own_libraries_out(cmd: &mut Command) {
    let Some(appdir) = std::env::var_os("APPDIR").filter(|d| cfg!(target_os = "linux") && !d.is_empty()) else { return };
    for (key, value) in std::env::vars_os() {
        if let Some(kept) = without_dir(&value, Path::new(&appdir)) {
            if kept.is_empty() { cmd.env_remove(&key) } else { cmd.env(&key, kept) };
        }
    }
    for key in ["APPDIR", "APPIMAGE", "ARGV0", "OWD"] {
        cmd.env_remove(key);
    }
}

/// `value` as a path list without the entries inside `dir`; `None` if it has none.
fn without_dir(value: &std::ffi::OsStr, dir: &Path) -> Option<std::ffi::OsString> {
    let all: Vec<PathBuf> = std::env::split_paths(value).collect();
    let kept: Vec<&PathBuf> = all.iter().filter(|p| !p.starts_with(dir)).collect();
    if kept.len() == all.len() {
        return None;
    }
    std::env::join_paths(kept.into_iter().filter(|p| !p.as_os_str().is_empty())).ok()
}

/// Put the computer to sleep.
pub fn sleep_now() -> io::Result<()> {
    let mut cmd = sleep_command();
    let out = cmd.output()?;
    if out.status.success() {
        return Ok(());
    }
    Err(io::Error::other(format!("The computer refused to sleep. {}", String::from_utf8_lossy(&out.stderr).trim())))
}

#[cfg(target_os = "macos")]
fn sleep_command() -> Command {
    let mut c = Command::new("/usr/bin/pmset");
    c.arg("sleepnow");
    c
}

#[cfg(windows)]
fn sleep_command() -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut c = Command::new("powershell.exe");
    c.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "Add-Type -AssemblyName System.Windows.Forms; if (-not [System.Windows.Forms.Application]::SetSuspendState('Suspend', $false, $false)) { exit 1 }",
    ])
    .creation_flags(CREATE_NO_WINDOW);
    c
}

#[cfg(not(any(target_os = "macos", windows)))]
fn sleep_command() -> Command {
    let mut c = Command::new("systemctl");
    c.arg("suspend");
    own_libraries_out(&mut c);
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, path: &Path, opens: &[&str]) -> Entry {
        Entry { id: id.into(), name: id.into(), path: path.into(), opens: opens.iter().map(|s| s.to_string()).collect(), version: "1.0.0".into() }
    }

    #[test]
    fn offers_only_other_installed_apps_that_open_every_file() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        std::fs::write(&app, "").unwrap();
        let dir = tmp.path().join(DIR);
        assert!(targets(&dir, "me", &["a.mp4".into()]).is_empty(), "no folder yet");
        write_entry(&dir, &entry("me", &app, &["mp4"])).unwrap();
        write_entry(&dir, &entry("video", &app, &["mp4", "mkv"])).unwrap();
        write_entry(&dir, &entry("sound", &app, &["mp3"])).unwrap();
        write_entry(&dir, &entry("gone", &tmp.path().join("removed"), &["mp4"])).unwrap();
        std::fs::write(dir.join("broken.json"), "{").unwrap();
        let ids = |f: &[&str]| -> Vec<String> {
            let files: Vec<PathBuf> = f.iter().map(PathBuf::from).collect();
            targets(&dir, "me", &files).into_iter().map(|e| e.id).collect()
        };
        assert_eq!(ids(&["a.MP4", "b.mkv"]), ["video"]);
        assert!(ids(&["a.mp4", "b.mp3"]).is_empty());
        assert!(ids(&[]).is_empty());
        write_entry(&dir, &entry("any", &app, &["*"])).unwrap();
        assert_eq!(ids(&["a.mp4", "b.xyz", "folder"]), ["any"]);
        let folder = tmp.path().join("clips.mp4");
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(ids(&[folder.to_str().unwrap()]), ["any"], "a folder that is called like a video");
    }

    #[test]
    fn registers_this_program() {
        let tmp = tempfile::tempdir().unwrap();
        register(tmp.path(), "me", "Me", "1.2.3", &["MP4"]).unwrap();
        let found = targets(tmp.path(), "other", &["a.mp4".into()]);
        assert_eq!((found.len(), found[0].opens[0].as_str()), (1, "mp4"));
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1, "no temporary file left");
        assert_eq!(installed(tmp.path())[0].version, "1.2.3");
        assert!(start(tmp.path(), HUB).is_err());
        let old = std::fs::read_to_string(tmp.path().join("me.json")).unwrap().replace(",\n  \"version\": \"1.2.3\"", "");
        std::fs::write(tmp.path().join("me.json"), old).unwrap();
        assert_eq!(installed(tmp.path())[0].version, "", "a note without a version");
    }

    #[test]
    fn keeps_one_language_for_all_apps() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(DIR);
        assert_eq!(language(&dir), None);
        set_language(&dir, None).unwrap();
        set_language(&dir, Some("de")).unwrap();
        assert_eq!(language(&dir), Some("de"));
        assert_eq!(language_script(Some(dir.clone())), "window.SMITHY_LANGUAGE = \"de\";");
        assert!(installed(&dir).is_empty(), "it is no app");
        std::fs::write(dir.join(LANGUAGE), "\"; alert(1)").unwrap();
        assert_eq!(language_script(Some(dir.clone())), "window.SMITHY_LANGUAGE = \"\";");
        set_language(&dir, None).unwrap();
        assert_eq!(language(&dir), None);
        assert_eq!(language_script(None), "window.SMITHY_LANGUAGE = \"\";");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hands_files_over_by_name() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let (app, log) = (tmp.path().join("app"), tmp.path().join("log"));
        std::fs::write(&app, format!("#!/bin/sh\nprintf '%s|' \"$@\" > '{0}.part'; mv '{0}.part' '{0}'\n", log.display())).unwrap();
        std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o755)).unwrap();
        let file = tmp.path().join("a clip's name; $HOME.mp4");
        let dir = tmp.path().join(DIR);
        write_entry(&dir, &entry("video", &app, &["mp4"])).unwrap();
        assert!(send(&dir, "me", "video", std::slice::from_ref(&file)).is_err(), "missing file");
        std::fs::write(&file, "x").unwrap();
        send(&dir, "me", "video", std::slice::from_ref(&file)).unwrap();
        for _ in 0..200 {
            if log.exists() { break; }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(std::fs::read_to_string(&log).unwrap(), format!("{}|", file.display()));
        assert!(send(&dir, "me", "../video", &[file]).is_err());
    }

    #[test]
    fn reads_only_existing_files_it_can_open_from_arguments() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.PDF"), "").unwrap();
        std::fs::write(tmp.path().join("b.txt"), "").unwrap();
        let got = files_from_args(["--flag", "a.PDF", "b.txt", "missing.pdf"], tmp.path(), &["pdf"]);
        assert_eq!(got, [tmp.path().join("a.PDF")]);
        std::fs::create_dir(tmp.path().join("c.pdf")).unwrap();
        assert!(files_from_args(["c.pdf"], tmp.path(), &["pdf"]).is_empty());
        let got = files_from_args(["--flag", "b.txt", "c.pdf", "gone"], tmp.path(), &["*"]);
        assert_eq!(got, [tmp.path().join("b.txt"), tmp.path().join("c.pdf")]);
    }

    #[cfg(unix)]
    #[test]
    fn drops_only_its_own_library_paths() {
        let dir = Path::new("/tmp/.mount_x");
        let f = |s: &str| without_dir(s.as_ref(), dir).map(|v| v.into_string().unwrap());
        assert_eq!(f("/usr/lib:/lib"), None);
        assert_eq!(f("/tmp/.mount_x/usr/lib:/lib").as_deref(), Some("/lib"));
        assert_eq!(f("/tmp/.mount_x/usr/lib").as_deref(), Some(""));
    }
}
