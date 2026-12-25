//! `#[tauri::command]` handlers — one per former FastAPI route.
//!
//! Binary audio travels as raw IPC bodies (no base64): the frontend calls
//! `invoke(cmd, Uint8Array, { headers })` and binary results come back as
//! `tauri::ipc::Response` (an ArrayBuffer in JS). FFmpeg progress is pushed
//! to the UI as `ffmpeg-progress` events.

use crate::batch;
use crate::denoise::{self, NoiseProfile};
use crate::engine::{self, EncodeOptions, MediaInfo, Tags, Tools};
use crate::loudness::{self, Loudness};
use crate::record::{self, Recorder};
use crate::recovery::{AudioSpec, Listing, Recovery};
use crate::{finish, open, prefs, report, wav};
use serde::Serialize;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tauri::ipc::{InvokeBody, Request, Response};
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_dialog::DialogExt;

pub const MAX_BYTES: usize = 4 * 1024 * 1024 * 1024 - 1; // 4 GiB

pub struct AppState {
    pub session: PathBuf,
    pub config_dir: PathBuf,
    /// `Some(report path)` when launched with `--ui-self-test`.
    pub ui_self_test: Option<Option<PathBuf>>,
    tools: OnceLock<Tools>,
    /// Folder last chosen in `pick_export_folder`; the only place `export_section` writes to.
    export_folder: Mutex<Option<PathBuf>>,
    /// Last file written by `export_audio`.
    exported: Mutex<Option<PathBuf>>,
    /// Noise last measured by `learn_noise`, used by `reduce_noise`.
    noise: Mutex<Option<Arc<NoiseProfile>>>,
    pub recovery: Arc<Recovery>,
    pub recorder: Arc<Recorder>,
    batch: Mutex<Batch>,
    /// Number of the last batch run that was cancelled.
    batch_cancelled: tokio::sync::watch::Sender<u32>,
}

/// Folders chosen in `pick_batch_folder`, and the files found by `scan_batch`.
#[derive(Default)]
struct Batch {
    input: Option<PathBuf>,
    output: Option<PathBuf>,
    files: Vec<PathBuf>,
}

impl AppState {
    pub fn new(session: PathBuf, config_dir: PathBuf, ui_self_test: Option<Option<PathBuf>>) -> Self {
        // A self-test must not meet, or leave, anything in the user's own folder.
        let (recovery, recordings) = if ui_self_test.is_some() {
            (session.join("recovery"), session.join("recordings"))
        } else {
            (crate::paths::recovery_dir(), crate::paths::recordings_dir())
        };
        AppState {
            session,
            config_dir,
            ui_self_test,
            tools: OnceLock::new(),
            export_folder: Mutex::new(None),
            exported: Mutex::new(None),
            noise: Mutex::new(None),
            recovery: Arc::new(Recovery::new(recovery)),
            recorder: Arc::new(Recorder::new(recordings)),
            batch: Mutex::default(),
            batch_cancelled: tokio::sync::watch::Sender::new(0),
        }
    }

    /// Resolved on first use so a missing ffmpeg is reported in the UI, not at launch.
    pub fn tools(&self) -> Result<&Tools, String> {
        if let Some(t) = self.tools.get() {
            return Ok(t);
        }
        let t = Tools::resolve()?;
        Ok(self.tools.get_or_init(|| t))
    }

    /// Before the app exits: end running conversions and their ffmpeg.
    pub fn stop_batch(&self) {
        self.batch_cancelled.send_replace(u32::MAX);
        batch::finish();
    }

    pub(crate) fn job_dir(&self, prefix: &str) -> Result<PathBuf, String> {
        let dir = self.session.join(format!("{prefix}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).map_err(|e| format!("could not create scratch folder: {e}"))?;
        Ok(dir)
    }
}

/// Removes a scratch folder when dropped, on success and on every error path.
pub struct Scratch(pub PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        // On Windows a stopped ffmpeg holds its files for a moment longer.
        for _ in 0..50 {
            match std::fs::remove_dir_all(&self.0) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                _ => return,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Serialize)]
struct ProgressEvent {
    stage: &'static str,
    percent: i64,
}

/// Throttled progress emitter: one event per whole percent.
pub(crate) fn progress_emitter(app: &AppHandle, stage: &'static str) -> impl Fn(f64) + Send + Sync {
    let app = app.clone();
    let last = AtomicI64::new(-1);
    move |p: f64| {
        let pct = (p * 100.0).round() as i64;
        if last.swap(pct, Ordering::Relaxed) != pct {
            let _ = app.emit("ffmpeg-progress", ProgressEvent { stage, percent: pct });
        }
    }
}

fn check_size(bytes: u64) -> Result<(), String> {
    match bytes {
        0..12 => Err("Empty audio body".into()),
        n if n > MAX_BYTES as u64 => Err("Audio is larger than 4 GiB".into()),
        _ => Ok(()),
    }
}

pub(crate) fn raw_body(request: &Request<'_>) -> Result<Vec<u8>, String> {
    match request.body() {
        InvokeBody::Raw(bytes) => check_size(bytes.len() as u64).map(|()| bytes.clone()),
        InvokeBody::Json(_) => Err("expected raw binary audio in the request body".into()),
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Header value, percent-decoded (the frontend URI-encodes non-ASCII text).
pub(crate) fn header(request: &Request<'_>, name: &str) -> Option<String> {
    request
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(percent_decode)
}

pub(crate) fn header_num<T: std::str::FromStr>(request: &Request<'_>, name: &str) -> Option<T> {
    header(request, name).and_then(|v| v.trim().parse().ok())
}

fn header_tags(request: &Request<'_>) -> Tags {
    Tags::new(header(request, "x-title").as_deref(), header(request, "x-artist").as_deref())
}

/// File stem made safe for use as a download name.
pub(crate) fn safe_stem(name: &str, fallback: &str) -> String {
    let stem = Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let cleaned: String = stem
        .chars()
        .map(|c| if c.is_alphanumeric() || " -_.()[]".contains(c) { c } else { '_' })
        .collect();
    let cleaned = cleaned.trim_matches(|c| c == ' ' || c == '.' || c == '_').chars().take(120).collect::<String>();
    if cleaned.is_empty() { fallback.to_string() } else { cleaned }
}

/// Create an empty `<stem>.<ext>` in `folder`, or `<stem> (2).<ext>` and so on
/// when the name is taken, so an existing file is never replaced.
pub fn reserve_file(folder: &Path, stem: &str, ext: &str) -> Result<PathBuf, String> {
    for n in 1..10_000 {
        let name = if n == 1 { format!("{stem}.{ext}") } else { format!("{stem} ({n}).{ext}") };
        let path = folder.join(name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("could not save {}: {e}", path.display())),
        }
    }
    Err(format!("too many files named {stem}.{ext}"))
}

fn safe_suffix(name: &str) -> String {
    Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .filter(|e| (1..=6).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(|e| format!(".{e}"))
        .unwrap_or_else(|| ".bin".into())
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub struct Health {
    ok: bool,
    version: &'static str,
    ffmpeg: Option<String>,
    ffprobe: Option<String>,
    ffmpeg_version: Option<String>,
    detail: Option<String>,
}

#[tauri::command]
pub async fn health(state: State<'_, AppState>) -> Result<Health, String> {
    let version = env!("CARGO_PKG_VERSION");
    Ok(match state.tools() {
        Ok(t) => Health {
            ok: true,
            version,
            ffmpeg: Some(t.ffmpeg.display().to_string()),
            ffprobe: Some(t.ffprobe.display().to_string()),
            ffmpeg_version: engine::version(t).await.ok(),
            detail: None,
        },
        Err(e) => Health { ok: false, version, ffmpeg: None, ffprobe: None, ffmpeg_version: None, detail: Some(e) },
    })
}

#[derive(Serialize)]
pub struct ImportResult {
    id: String,
    name: String,
    original_name: String,
    source: MediaInfo,
}

/// Body: the file's bytes. Header `x-file-name`. Converts any media to float WAV.
#[tauri::command]
pub async fn import_audio(
    app: AppHandle,
    state: State<'_, AppState>,
    request: Request<'_>,
) -> Result<ImportResult, String> {
    finish::stop(&app);
    let bytes = raw_body(&request)?;
    let original = header(&request, "x-file-name").unwrap_or_else(|| "audio".into());
    import(&app, &state, original, async |src| tokio::fs::write(src, bytes).await).await
}

/// Files handed over by the system, see open.rs.
#[tauri::command]
pub fn take_opened(opened: State<'_, open::Opened>) -> Vec<open::OpenedFile> {
    opened.take()
}

/// Let the user choose files; they wait for `take_opened` like the ones from the system.
#[tauri::command]
pub async fn choose_files(window: tauri::WebviewWindow, opened: State<'_, open::Opened>, multiple: bool, title: String) -> Result<bool, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let done = move |picked: Option<Vec<tauri_plugin_dialog::FilePath>>| drop(tx.send(picked));
    let dialog = window.dialog().file().set_parent(&window).set_title(title).add_filter("Audio", batch::EXTENSIONS).add_filter("*.*", &["*"]);
    if multiple {
        dialog.pick_files(done);
    } else {
        dialog.pick_file(move |picked| done(picked.map(|p| vec![p])));
    }
    let picked = rx.await.ok().flatten().unwrap_or_default();
    Ok(opened.add(picked.into_iter().filter_map(|p| p.into_path().ok()).collect()))
}

/// The same as `import_audio` for a file from `take_opened`.
#[tauri::command]
pub async fn import_opened(
    app: AppHandle,
    state: State<'_, AppState>,
    opened: State<'_, open::Opened>,
    id: String,
) -> Result<ImportResult, String> {
    finish::stop(&app);
    let (name, path) = opened.claim(&id).ok_or("Unknown file")?;
    let size = tokio::fs::metadata(&path).await.map_err(|e| format!("Could not read {name}: {e}"))?.len();
    check_size(size)?;
    let copy_error = |e| std::io::Error::other(format!("Could not read {name}: {e}"));
    import(&app, &state, name.clone(), async |src| tokio::fs::copy(&path, src).await.map(drop).map_err(copy_error)).await
}

/// `fetch` puts the media file at the path it is given.
async fn import(
    app: &AppHandle,
    state: &AppState,
    original: String,
    fetch: impl AsyncFnOnce(&Path) -> std::io::Result<()>,
) -> Result<ImportResult, String> {
    let tools = state.tools()?.clone();
    let id = uuid::Uuid::new_v4().simple().to_string();
    let folder = state.session.join(&id);
    tokio::fs::create_dir_all(&folder).await.map_err(|e| e.to_string())?;
    let src = folder.join(format!("source{}", safe_suffix(&original)));
    let wav = folder.join("audio.wav");

    let result = async {
        fetch(&src).await.map_err(|e| e.to_string())?;
        let info = engine::probe(&tools, &src).await?;
        let progress = progress_emitter(app, "decode");
        engine::decode_to_wav(&tools, &src, &wav, info.duration, Some(&progress)).await?;
        Ok::<_, String>(info)
    }
    .await;

    let _ = tokio::fs::remove_file(&src).await; // only the decoded WAV is kept
    match result {
        Ok(source) => Ok(ImportResult { id, name: safe_stem(&original, "audio"), original_name: original, source }),
        Err(e) => {
            let _ = tokio::fs::remove_dir_all(&folder).await;
            Err(e)
        }
    }
}

/// The decoded WAV of an import, as raw bytes.
#[tauri::command]
pub async fn get_audio(state: State<'_, AppState>, id: String) -> Result<Response, String> {
    if !valid_id(&id) {
        return Err("Unknown audio id".into());
    }
    let bytes = tokio::fs::read(state.session.join(&id).join("audio.wav"))
        .await
        .map_err(|_| "Audio not found (it may have been cleaned up)".to_string())?;
    Ok(Response::new(bytes))
}

#[derive(Serialize)]
pub struct ExportResult {
    /// Where the file was saved; `None` if the user cancelled the dialog.
    path: Option<String>,
    file_name: String,
}

/// Body: rendered 32-bit float WAV. Headers: `x-format`, `x-filename`,
/// `x-bit-depth`, `x-bitrate`, `x-sample-rate`, `x-title`, `x-artist`. Asks where to save, then encodes.
#[tauri::command]
pub async fn export_audio(
    app: AppHandle,
    state: State<'_, AppState>,
    request: Request<'_>,
) -> Result<ExportResult, String> {
    finish::stop(&app);
    let bytes = raw_body(&request)?;
    let format = header(&request, "x-format").unwrap_or_else(|| "wav".into()).to_lowercase();
    let fmt = engine::export_format(&format).ok_or(engine::NO_FORMAT)?;
    let defaults = EncodeOptions::of(&format);
    let opts = EncodeOptions {
        bit_depth: header_num(&request, "x-bit-depth").unwrap_or(defaults.bit_depth),
        bitrate: header_num(&request, "x-bitrate").unwrap_or(defaults.bitrate),
        sample_rate: header_num(&request, "x-sample-rate"),
        tags: header_tags(&request),
        ..defaults
    };
    let stem = safe_stem(&format!("{}.x", header(&request, "x-filename").unwrap_or_default()), "edit");
    let file_name = format!("{stem}.{}", fmt.ext);
    let tools = state.tools()?.clone();

    // Destination first, so cancelling never costs an encode.
    let dest: Option<PathBuf> = match (&state.ui_self_test, header(&request, "x-save-path")) {
        (Some(_), Some(p)) => Some(PathBuf::from(p)), // self-test only: no dialog to click
        _ => {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let mut dialog = app.dialog().file().set_file_name(&file_name).add_filter(fmt.label, &[fmt.ext]);
            if let Some(dir) = dirs::download_dir() {
                dialog = dialog.set_directory(dir);
            }
            dialog.save_file(move |picked| {
                let _ = tx.send(picked);
            });
            rx.await.ok().flatten().and_then(|fp| fp.into_path().ok())
        }
    };
    let Some(dest) = dest else {
        return Ok(ExportResult { path: None, file_name });
    };

    let job = Scratch(state.job_dir("export")?);
    let rendered = job.0.join("render.wav");
    let out = job.0.join(format!("out.{}", fmt.ext));
    tokio::fs::write(&rendered, &bytes).await.map_err(|e| e.to_string())?;
    drop(bytes);
    let progress = progress_emitter(&app, "encode");
    engine::encode(&tools, &rendered, &out, &opts, Some(&progress)).await?;
    if tokio::fs::rename(&out, &dest).await.is_err() {
        // different volume: copy instead
        tokio::fs::copy(&out, &dest).await.map_err(|e| format!("could not save {}: {e}", dest.display()))?;
    }
    let file_name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(file_name);
    *state.exported.lock().map_err(|e| e.to_string())? = Some(dest.clone());
    Ok(ExportResult { path: Some(dest.display().to_string()), file_name })
}

/// Native folder dialog; `None` if cancelled.
async fn ask_folder(window: &tauri::WebviewWindow, title: String, start: Option<PathBuf>) -> Option<PathBuf> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut dialog = window.dialog().file().set_parent(window).set_title(title);
    if let Some(dir) = start {
        dialog = dialog.set_directory(dir);
    }
    dialog.pick_folder(move |picked| {
        let _ = tx.send(picked);
    });
    rx.await.ok().flatten().and_then(|fp| fp.into_path().ok())
}

/// Ask for the folder that receives a split export; `None` if cancelled.
#[tauri::command]
pub async fn pick_export_folder(window: tauri::WebviewWindow, state: State<'_, AppState>, title: String) -> Result<Option<String>, String> {
    let folder = if state.ui_self_test.is_some() {
        Some(state.job_dir("sections")?) // self-test only: no dialog to click
    } else {
        ask_folder(&window, title, dirs::download_dir()).await
    };
    let shown = folder.as_ref().map(|f| f.display().to_string());
    *state.export_folder.lock().map_err(|e| e.to_string())? = folder;
    Ok(shown)
}

/// Body: 32-bit float WAV of one section. Headers: `x-format`, `x-filename`,
/// `x-title`, `x-artist`.
/// Encodes it into the folder chosen in `pick_export_folder`.
#[tauri::command]
pub async fn export_section(
    app: AppHandle,
    state: State<'_, AppState>,
    request: Request<'_>,
) -> Result<ExportResult, String> {
    let folder = state.export_folder.lock().map_err(|e| e.to_string())?.clone().ok_or("No export folder chosen")?;
    let bytes = raw_body(&request)?;
    let format = header(&request, "x-format").unwrap_or_else(|| "wav".into()).to_lowercase();
    let fmt = engine::export_format(&format).ok_or(engine::NO_FORMAT)?;
    let stem = safe_stem(&format!("{}.x", header(&request, "x-filename").unwrap_or_default()), "section");
    let opts = EncodeOptions { tags: header_tags(&request), ..EncodeOptions::of(&format) };
    let tools = state.tools()?.clone();

    let job = Scratch(state.job_dir("export")?);
    let rendered = job.0.join("render.wav");
    let out = job.0.join(format!("out.{}", fmt.ext));
    tokio::fs::write(&rendered, &bytes).await.map_err(|e| e.to_string())?;
    drop(bytes);
    let progress = progress_emitter(&app, "encode");
    engine::encode(&tools, &rendered, &out, &opts, Some(&progress)).await?;

    let dest = reserve_file(&folder, &stem, fmt.ext)?;
    if let Err(e) = tokio::fs::copy(&out, &dest).await {
        let _ = tokio::fs::remove_file(&dest).await; // only the placeholder made above
        return Err(format!("could not save {}: {e}", dest.display()));
    }
    let file_name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(ExportResult { path: Some(dest.display().to_string()), file_name })
}

/// Body: 32-bit float WAV. Headers `x-effect`, `x-params` (URI-encoded JSON).
#[tauri::command]
pub async fn apply_effect(
    app: AppHandle,
    state: State<'_, AppState>,
    request: Request<'_>,
) -> Result<Response, String> {
    let bytes = raw_body(&request)?;
    let effect = header(&request, "x-effect").ok_or("missing effect name")?;
    if !engine::EFFECTS.contains(&effect.as_str()) {
        return Err(format!("Effect must be one of {}", engine::EFFECTS.join(", ")));
    }
    let params: Map<String, Value> = match header(&request, "x-params") {
        None => Map::new(),
        Some(text) => match serde_json::from_str(&text) {
            Ok(Value::Object(m)) => m,
            _ => return Err("params must be a JSON object".into()),
        },
    };
    let tools = state.tools()?.clone();
    let job = Scratch(state.job_dir("fx")?);
    let src = job.0.join("in.wav");
    let out = job.0.join("out.wav");
    tokio::fs::write(&src, &bytes).await.map_err(|e| e.to_string())?;
    drop(bytes);
    let progress = progress_emitter(&app, "effect");
    engine::apply_effect(&tools, &src, &out, &effect, &params, Some(&progress)).await?;
    let result = tokio::fs::read(&out).await.map_err(|e| e.to_string())?;
    Ok(Response::new(result))
}

#[derive(Serialize)]
pub struct NoiseInfo {
    /// RMS level of the sample in dBFS; `None` for digital silence.
    level_db: Option<f64>,
    spread_db: f64,
}

/// Body: 32-bit float WAV of pure background noise. Remembers its spectrum for `reduce_noise`.
#[tauri::command]
pub async fn learn_noise(state: State<'_, AppState>, request: Request<'_>) -> Result<NoiseInfo, String> {
    let bytes = raw_body(&request)?;
    let profile = tauri::async_runtime::spawn_blocking(move || {
        let sample = wav::read(&bytes)?;
        NoiseProfile::learn(&sample.channels, sample.rate)
    })
    .await
    .map_err(|e| e.to_string())??;
    let info = NoiseInfo { level_db: profile.level_db, spread_db: profile.spread_db };
    *state.noise.lock().map_err(|e| e.to_string())? = Some(Arc::new(profile));
    Ok(info)
}

/// Body: 32-bit float WAV of a piece of the recording. Headers: `x-reduction-db`,
/// `x-lead` and `x-keep` (frames to skip and to return: the rest is context for the
/// gate, so that separately cleaned pieces join without a seam).
#[tauri::command]
pub async fn reduce_noise(state: State<'_, AppState>, request: Request<'_>) -> Result<Response, String> {
    let bytes = raw_body(&request)?;
    let reduction: f64 = header_num(&request, "x-reduction-db").ok_or("missing reduction")?;
    if !(0.0..=denoise::MAX_REDUCTION_DB).contains(&reduction) {
        return Err(format!("Reduction must be between 0 and {} dB", denoise::MAX_REDUCTION_DB));
    }
    let lead: usize = header_num(&request, "x-lead").unwrap_or(0);
    let keep: Option<usize> = header_num(&request, "x-keep");
    let profile = state.noise.lock().map_err(|e| e.to_string())?.clone().ok_or("Choose a noise sample first")?;
    let cleaned = tauri::async_runtime::spawn_blocking(move || {
        let audio = wav::read(&bytes)?;
        drop(bytes);
        let mut out = denoise::reduce(&audio.channels, audio.rate, &profile, reduction);
        for channel in &mut out {
            channel.drain(..lead.min(channel.len()));
            channel.truncate(keep.unwrap_or(usize::MAX));
        }
        Ok::<_, String>(wav::write(&out, audio.rate))
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(Response::new(cleaned))
}

#[derive(Serialize)]
pub struct LoudnessReport {
    /// Stored WAV, for `normalize_loudness`, `get_audio` and `discard_audio`.
    id: String,
    loudness: Loudness,
}

/// Body: 32-bit float WAV. Keeps it in the session folder and measures it.
#[tauri::command]
pub async fn measure_loudness(state: State<'_, AppState>, request: Request<'_>) -> Result<LoudnessReport, String> {
    let bytes = raw_body(&request)?;
    let tools = state.tools()?.clone();
    let id = uuid::Uuid::new_v4().simple().to_string();
    let folder = state.session.join(&id);
    tokio::fs::create_dir_all(&folder).await.map_err(|e| e.to_string())?;
    let scratch = Scratch(folder);
    let path = scratch.0.join("audio.wav");
    tokio::fs::write(&path, &bytes).await.map_err(|e| e.to_string())?;
    drop(bytes);
    let loudness = loudness::measure(&tools, &path).await?;
    std::mem::forget(scratch); // keep it until `discard_audio`
    Ok(LoudnessReport { id, loudness })
}

#[derive(Serialize)]
pub struct NormalizeReport {
    id: String,
    #[serde(flatten)]
    result: loudness::Normalized,
}

/// Bring audio kept by `measure_loudness` to a target. The result is a new WAV under its own id.
#[tauri::command]
pub async fn normalize_loudness(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    target_lufs: f64,
    ceiling_db: f64,
) -> Result<NormalizeReport, String> {
    if !valid_id(&id) {
        return Err("Unknown audio id".into());
    }
    let tools = state.tools()?.clone();
    let src = state.session.join(&id).join("audio.wav");
    let out_id = uuid::Uuid::new_v4().simple().to_string();
    let folder = state.session.join(&out_id);
    tokio::fs::create_dir_all(&folder).await.map_err(|e| e.to_string())?;
    let scratch = Scratch(folder);
    let progress = progress_emitter(&app, "loudness");
    let result =
        loudness::normalize(&tools, &src, &scratch.0.join("audio.wav"), target_lufs, ceiling_db, Some(&progress)).await?;
    std::mem::forget(scratch);
    Ok(NormalizeReport { id: out_id, result })
}

/// Delete audio kept in the session folder.
#[tauri::command]
pub async fn discard_audio(state: State<'_, AppState>, id: String) -> Result<(), String> {
    if !valid_id(&id) {
        return Err("Unknown audio id".into());
    }
    let _ = tokio::fs::remove_dir_all(state.session.join(&id)).await;
    Ok(())
}

#[tauri::command]
pub async fn generate_silence(
    state: State<'_, AppState>,
    duration: f64,
    sample_rate: Option<u32>,
    channels: Option<u32>,
) -> Result<Response, String> {
    if !(duration > 0.0 && duration <= 3600.0) {
        return Err("duration must be between 0 and 3600 seconds".into());
    }
    let sample_rate = sample_rate.unwrap_or(48_000);
    let channels = channels.unwrap_or(2);
    if !(8_000..=192_000).contains(&sample_rate) || !(1..=8).contains(&channels) {
        return Err("unsupported sample rate or channel count".into());
    }
    let tools = state.tools()?.clone();
    let job = Scratch(state.job_dir("gen")?);
    let out = job.0.join("silence.wav");
    engine::generate_silence(&tools, &out, duration, sample_rate, channels).await?;
    Ok(Response::new(tokio::fs::read(&out).await.map_err(|e| e.to_string())?))
}

// ---------------------------------------------------------------------------
// Crash recovery (recovery.rs)
// ---------------------------------------------------------------------------

/// Run a disk operation of the recovery copy off the UI thread.
async fn recover<T: Send + 'static>(
    state: &State<'_, AppState>,
    f: impl FnOnce(&Recovery) -> T + Send + 'static,
) -> Result<T, String> {
    let recovery = state.recovery.clone();
    tauri::async_runtime::spawn_blocking(move || f(&recovery)).await.map_err(|e| e.to_string())
}

/// Work left by crashed runs. `starting`: the page was just loaded, so whatever this
/// process still holds belongs to a page that is gone, and is offered as well.
#[tauri::command]
pub async fn recovery_list(state: State<'_, AppState>, starting: bool) -> Result<Listing, String> {
    recover(&state, move |r| {
        if starting {
            r.release();
        }
        r.list()
    })
    .await
}

#[tauri::command]
pub async fn recovery_open(state: State<'_, AppState>, id: String) -> Result<String, String> {
    recover(&state, move |r| r.open(&id)).await?
}

#[tauri::command]
pub async fn recovery_read_audio(state: State<'_, AppState>, id: String, block: u64) -> Result<Response, String> {
    recover(&state, move |r| r.read_audio(&id, block)).await?.map(Response::new)
}

/// Body: one block of planar 32-bit float samples. Headers: `x-audio-id`, `x-channels`, `x-frames`, `x-block`.
#[tauri::command]
pub async fn recovery_write_audio(state: State<'_, AppState>, request: Request<'_>) -> Result<(), String> {
    let InvokeBody::Raw(data) = request.body() else {
        return Err("expected raw binary audio in the request body".into());
    };
    let data = data.clone();
    let id = header(&request, "x-audio-id").ok_or("missing audio id")?;
    let number = |name| header_num::<u64>(&request, name).ok_or("missing audio format");
    let spec = AudioSpec { channels: number("x-channels")?, frames: number("x-frames")? };
    let block = number("x-block")?;
    recover(&state, move |r| r.write_audio(&id, spec, block, &data)).await?
}

#[tauri::command]
pub async fn recovery_save(state: State<'_, AppState>, project: String) -> Result<(), String> {
    recover(&state, move |r| r.save(&project)).await?
}

#[tauri::command]
pub async fn recovery_prune(state: State<'_, AppState>, keep: Vec<String>) -> Result<Vec<String>, String> {
    recover(&state, move |r| r.prune(&keep)).await
}

#[tauri::command]
pub async fn recovery_discard(state: State<'_, AppState>, id: String) -> Result<(), String> {
    recover(&state, move |r| r.discard(&id)).await?
}

/// Delete this app's own copy (recovery was turned off).
#[tauri::command]
pub async fn recovery_clear(state: State<'_, AppState>) -> Result<(), String> {
    recover(&state, |r| r.clear()).await?
}

/// Let go of an opened copy without deleting it (restoring it failed).
#[tauri::command]
pub async fn recovery_release(state: State<'_, AppState>) -> Result<(), String> {
    recover(&state, |r| r.release()).await
}

// ---------------------------------------------------------------------------
// Recording (record.rs)
// ---------------------------------------------------------------------------

/// Run something that waits for the sound card or the disk off the UI thread.
async fn with_recorder<T: Send + 'static>(
    state: &State<'_, AppState>,
    f: impl FnOnce(&Recorder) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let recorder = state.recorder.clone();
    tauri::async_runtime::spawn_blocking(move || f(&recorder)).await.map_err(|e| e.to_string())?
}

/// The microphones that can be chosen. Opens none of them.
#[tauri::command]
pub async fn list_microphones() -> Result<Vec<record::Microphone>, String> {
    tauri::async_runtime::spawn_blocking(record::microphones).await.map_err(|e| e.to_string())
}

/// Record from `microphone` (an id from `list_microphones`), else from the system's default one.
/// Reports `record:level` about 20 times a second.
#[tauri::command]
pub async fn record_start(
    app: AppHandle,
    state: State<'_, AppState>,
    microphone: Option<String>,
    gain_db: f32,
) -> Result<record::Started, String> {
    finish::stop(&app);
    with_recorder(&state, move |r| r.start(microphone, gain_db, move |level| drop(app.emit("record:level", level)))).await
}

#[tauri::command]
pub fn record_gain(state: State<'_, AppState>, gain_db: f32) {
    state.recorder.set_gain(gain_db);
}

/// Whether the recording ended by itself; `record_stop` tells why.
#[tauri::command]
pub fn record_ended(state: State<'_, AppState>) -> bool {
    state.recorder.ended()
}

#[tauri::command]
pub async fn record_stop(state: State<'_, AppState>) -> Result<record::Stopped, String> {
    with_recorder(&state, |r| r.stop()).await
}

/// Interleaved 32-bit float samples of a recording.
#[tauri::command]
pub async fn recording_read(state: State<'_, AppState>, id: String, from: u64, frames: u64) -> Result<Response, String> {
    with_recorder(&state, move |r| r.read(&id, from, frames)).await.map(Response::new)
}

/// Recordings a crash left behind.
#[tauri::command]
pub async fn recordings_left(state: State<'_, AppState>) -> Result<Vec<record::Recording>, String> {
    with_recorder(&state, |r| Ok(r.left())).await
}

#[tauri::command]
pub async fn recording_claim(state: State<'_, AppState>, id: String) -> Result<record::Recording, String> {
    with_recorder(&state, move |r| r.claim(&id)).await
}

#[tauri::command]
pub async fn recording_discard(state: State<'_, AppState>, id: String) -> Result<(), String> {
    with_recorder(&state, move |r| r.discard(&id)).await
}

// ---------------------------------------------------------------------------
// Batch convert (batch.rs)
// ---------------------------------------------------------------------------

/// Ask for the folder to read from (`output: false`) or the only one `convert_batch_file`
/// writes to. Resolves to the choice in effect: cancelling keeps the previous one.
#[tauri::command]
pub async fn pick_batch_folder(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    output: bool,
    title: String,
) -> Result<Option<String>, String> {
    let start = {
        let batch = state.batch.lock().map_err(|e| e.to_string())?;
        if output { batch.output.clone().or(batch.input.clone()) } else { batch.input.clone() }
    };
    let picked = if state.ui_self_test.is_some() {
        // self-test only: no dialog to click; convert what the split export wrote
        if output { Some(state.job_dir("batch")?) } else { state.export_folder.lock().map_err(|e| e.to_string())?.clone() }
    } else {
        ask_folder(&window, title, start.or_else(dirs::audio_dir)).await
    };
    let mut batch = state.batch.lock().map_err(|e| e.to_string())?;
    if picked.is_some() {
        if output {
            batch.output = picked;
        } else {
            batch.input = picked;
            batch.files.clear();
        }
    }
    let shown = if output { &batch.output } else { &batch.input };
    Ok(shown.as_ref().map(|p| p.display().to_string()))
}

#[derive(Serialize)]
pub struct BatchFiles {
    files: Vec<String>,
    other: usize,
    unreadable: usize,
    truncated: bool,
}

#[tauri::command]
pub async fn scan_batch(state: State<'_, AppState>, subfolders: bool) -> Result<BatchFiles, String> {
    let (input, output) = {
        let batch = state.batch.lock().map_err(|e| e.to_string())?;
        (batch.input.clone().ok_or("Choose a folder first")?, batch.output.clone())
    };
    let scan = tauri::async_runtime::spawn_blocking(move || batch::scan(&input, subfolders, output.as_deref()))
        .await
        .map_err(|e| e.to_string())??;
    let files = scan.files.iter().map(|p| p.display().to_string()).collect();
    state.batch.lock().map_err(|e| e.to_string())?.files = scan.files;
    Ok(BatchFiles { files, other: scan.other, unreadable: scan.unreadable, truncated: scan.truncated })
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchOptions {
    format: String,
    bit_depth: Option<u32>,
    bitrate: Option<u32>,
    sample_rate: Option<u32>,
    target_lufs: Option<f64>,
    /// Instead of the one in each file.
    artist: Option<String>,
}

/// Convert file number `index` of the last scan. `run` is the number `cancel_batch` refers to.
#[tauri::command]
pub async fn convert_batch_file(
    app: AppHandle,
    state: State<'_, AppState>,
    run: u32,
    index: usize,
    options: BatchOptions,
) -> Result<batch::Converted, String> {
    finish::stop(&app);
    let (input, output, rel) = {
        let batch = state.batch.lock().map_err(|e| e.to_string())?;
        let rel = batch.files.get(index).cloned().ok_or("Unknown file")?;
        (batch.input.clone().ok_or("Choose a folder first")?, batch.output.clone().ok_or("No output folder chosen")?, rel)
    };
    let defaults = EncodeOptions::of(&options.format);
    let encode = EncodeOptions {
        bit_depth: options.bit_depth.unwrap_or(defaults.bit_depth),
        bitrate: options.bitrate.unwrap_or(defaults.bitrate),
        sample_rate: options.sample_rate,
        tags: Tags::new(None, options.artist.as_deref()),
        ..defaults
    };
    let tools = state.tools()?.clone();
    let scratch = Scratch(state.job_dir("batch")?);
    let last = Mutex::new(("", -1));
    let progress = |stage: &'static str, p: f64| {
        let now = (stage, (p * 100.0).round() as i64);
        if last.lock().is_ok_and(|mut l| std::mem::replace(&mut *l, now) != now) {
            let _ = app.emit("ffmpeg-progress", ProgressEvent { stage, percent: now.1 });
        }
    };
    let mut cancelled = state.batch_cancelled.subscribe();
    let cancelled = async move {
        if cancelled.wait_for(|n| *n >= run).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    let job = batch::Job { input: &input, rel: &rel, output: &output, options: &encode, target_lufs: options.target_lufs };
    batch::convert(&tools, job, scratch, &progress, cancelled).await
}

#[tauri::command]
pub fn cancel_batch(state: State<'_, AppState>, run: u32) {
    state.batch_cancelled.send_replace(run);
}

// ---------------------------------------------------------------------------
// When finished (finish.rs), error report (report.rs)
// ---------------------------------------------------------------------------

/// A batch conversion (`batch: true`) or a mixdown has ended. Does what the user chose for
/// that; the page plays the sound.
#[tauri::command]
pub fn work_ended(app: AppHandle, state: State<'_, AppState>, batch: bool, tally: finish::Tally) -> finish::Plan {
    let plan = finish::plan(finish::WhenFinished::from_prefs(&prefs::load(&state.config_dir)), tally);
    let place = if batch {
        state.batch.lock().ok().and_then(|b| b.output.clone())
    } else {
        state.exported.lock().ok().and_then(|e| e.clone())
    };
    if let Some(place) = place.filter(|_| plan.open_folder) {
        tauri::async_runtime::spawn_blocking(move || finish::show(&place));
    }
    if plan.sleep {
        finish::start(&app);
    }
    plan
}

#[tauri::command]
pub fn cancel_sleep(app: AppHandle) {
    finish::stop(&app);
}

/// Text for the clipboard. `files` are names that must not appear in it.
#[tauri::command]
pub async fn error_report(
    error: String,
    files: Vec<String>,
    context: std::collections::BTreeMap<String, String>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || report::build(&error, &files, &context)).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_preferences(state: State<'_, AppState>) -> Map<String, Value> {
    prefs::load(&state.config_dir)
}

#[tauri::command]
pub fn set_preferences(state: State<'_, AppState>, update: Map<String, Value>) -> Result<Map<String, Value>, String> {
    prefs::save(&state.config_dir, &update)
}

/// Called by the frontend's `__AE_SELFTEST__()` when launched with `--ui-self-test`.
#[tauri::command]
pub fn self_test_report(app: AppHandle, state: State<'_, AppState>, report: Value) -> Result<(), String> {
    let Some(target) = &state.ui_self_test else {
        return Err("not in self-test mode".into());
    };
    let ok = report.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let written = crate::write_report(target.as_deref(), &report);
    let passed = ok && written;
    crate::UI_SELF_TEST_PASSED.store(passed, std::sync::atomic::Ordering::SeqCst);
    app.exit(if passed { 0 } else { 1 });
    Ok(())
}

/// The newest release, if it is newer than this app.
#[tauri::command]
pub async fn newer_version(app: tauri::AppHandle) -> Option<String> {
    let current = app.package_info().version.to_string();
    tauri::async_runtime::spawn_blocking(move || crate::update::check("audio-smithy", &current)).await.ok().flatten()
}

#[tauri::command]
pub fn open_download_page() {
    crate::update::open_page("audio-smithy", dirs::config_dir().map(|d| d.join(crate::suite::DIR)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserving_never_replaces_a_file() {
        let dir = std::env::temp_dir().join(format!("ae-reserve-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("take - 01.wav"), b"keep me").unwrap();
        assert_eq!(reserve_file(&dir, "take - 01", "wav").unwrap(), dir.join("take - 01 (2).wav"));
        assert_eq!(reserve_file(&dir, "take - 01", "wav").unwrap(), dir.join("take - 01 (3).wav"));
        assert_eq!(reserve_file(&dir, "take - 02", "wav").unwrap(), dir.join("take - 02.wav"));
        assert_eq!(std::fs::read(dir.join("take - 01.wav")).unwrap(), b"keep me");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(reserve_file(&dir, "take", "wav").is_err()); // folder is gone
    }

    #[test]
    fn sanitizes_names() {
        assert_eq!(safe_stem("../../etc/passwd", "x"), "passwd");
        assert_eq!(safe_stem("My Mix: final?.wav", "x"), "My Mix_ final");
        assert_eq!(safe_stem("", "fallback"), "fallback");
        assert_eq!(safe_suffix("song.MP3"), ".mp3");
        assert_eq!(safe_suffix("weird.ext!"), ".bin");
        assert!(valid_id("0123456789abcdef0123456789abcdef"));
        assert!(!valid_id("../../etc"));
        assert_eq!(percent_decode("caf%C3%A9%20mix"), "café mix");
        assert_eq!(percent_decode("100%"), "100%");
    }
}
