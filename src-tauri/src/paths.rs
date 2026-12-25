//! Filesystem locations: user config, per-session scratch space and the
//! ffmpeg / ffprobe executables.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const APP_DIR: &str = "audio-editor";
const STALE_SESSION_AGE: Duration = Duration::from_secs(24 * 3600);

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(std::env::temp_dir)
}

/// `~/Library/Application Support/audio-editor`, `%APPDATA%\audio-editor`,
/// `~/.config/audio-editor` — the same folder the Python version used.
pub fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| home().join(".config")).join(APP_DIR)
}

/// `~/Library/Caches/audio-editor`, `%LOCALAPPDATA%\audio-editor`, `~/.cache/audio-editor`.
pub fn cache_dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join(APP_DIR)
}

/// `~/Library/Application Support/audio-editor/recovery`, `%LOCALAPPDATA%\audio-editor\recovery`,
/// `~/.local/share/audio-editor/recovery`. Not in the cache folder, which cleaners empty.
pub fn recovery_dir() -> PathBuf {
    data_dir().join("recovery")
}

/// Beside the recovery folder.
pub fn recordings_dir() -> PathBuf {
    data_dir().join("recordings")
}

fn data_dir() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(|| home().join(".local").join("share")).join(APP_DIR)
}

/// Create a fresh `session-<uuid>` scratch folder, removing sessions left
/// behind by crashed runs.
pub fn new_session_dir() -> std::io::Result<PathBuf> {
    let root = cache_dir();
    std::fs::create_dir_all(&root)?;
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().starts_with("session-") {
                continue;
            }
            let stale = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| SystemTime::now().duration_since(t).ok())
                .is_some_and(|age| age > STALE_SESSION_AGE);
            if stale {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    let dir = root.join(format!("session-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Resolve `ffmpeg` / `ffprobe`:
/// 1. the bundled sidecar next to the app executable (Tauri strips the
///    target-triple suffix when bundling `externalBin`),
/// 2. `src-tauri/binaries/<name>-<triple>` (dev runs and tests),
/// 3. `/opt/homebrew/bin`, `/usr/local/bin` (macOS GUI apps get a minimal PATH),
/// 4. the system `PATH`.
pub fn resolve_tool(name: &str) -> Option<PathBuf> {
    let exe = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let triple_exe = format!("{name}-{}{}", env!("TARGET_TRIPLE"), std::env::consts::EXE_SUFFIX);
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        candidates.push(dir.join(&exe));
        candidates.push(dir.join(&triple_exe));
    }
    candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("binaries").join(&triple_exe));
    if cfg!(unix) {
        candidates.push(PathBuf::from("/opt/homebrew/bin").join(&exe));
        candidates.push(PathBuf::from("/usr/local/bin").join(&exe));
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|d| d.join(&exe)));
    }
    candidates.into_iter().find(|p| is_executable(p))
}
