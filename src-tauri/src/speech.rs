//! "Speech to Text" for the page: what captions.rs can do, as commands. One download or
//! transcription at a time.

use crate::captions::{self, Captions, Cancel, Options, MODELS};
use crate::commands::{header, progress_emitter, raw_body, AppState, Scratch};
use crate::engine::{self, Tools};
use crate::finish;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use tauri::ipc::Request;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

/// The running download, transcription or separation, to cancel it.
#[derive(Default)]
pub struct Running(Mutex<Option<Cancel>>);

impl Running {
    pub fn start(&self) -> Result<Job<'_>, String> {
        let mut running = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if running.is_some() {
            return Err("Something is still running. Try again in a moment.".into());
        }
        let cancel = Cancel::default();
        *running = Some(cancel.clone());
        Ok(Job { running: self, cancel })
    }

    pub fn stop(&self) {
        if let Some(cancel) = &*self.0.lock().unwrap_or_else(|e| e.into_inner()) {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

pub struct Job<'a> {
    running: &'a Running,
    pub cancel: Cancel,
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        *self.running.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[derive(Serialize)]
pub struct ModelInfo {
    #[serde(flatten)]
    model: &'static captions::Model,
    installed: bool,
}

#[derive(Serialize)]
pub struct SpeechInfo {
    /// Why this computer cannot do it.
    problem: Option<String>,
    models: Vec<ModelInfo>,
    default_model: &'static str,
    /// Code and English name.
    languages: Vec<(&'static str, String)>,
}

fn model_dir() -> Result<PathBuf, String> {
    captions::model_dir().ok_or_else(|| "No folder for downloads was found".into())
}

#[tauri::command]
pub async fn speech_info() -> Result<SpeechInfo, String> {
    let dir = model_dir()?;
    Ok(SpeechInfo {
        problem: captions::supported().err().map(|e| e.to_string()),
        models: MODELS.iter().map(|model| ModelInfo { installed: captions::installed(&dir, model).is_some(), model }).collect(),
        default_model: captions::DEFAULT_MODEL,
        languages: captions::languages(),
    })
}

/// The page has asked the user before.
#[tauri::command]
pub async fn speech_download(app: AppHandle, running: State<'_, Running>, model: String) -> Result<(), String> {
    let model = captions::model(&model).ok_or("Unknown speech model")?;
    let dir = model_dir()?;
    let job = running.start()?;
    let cancel = job.cancel.clone();
    let progress = progress_emitter(&app, "download");
    tauri::async_runtime::spawn_blocking(move || {
        captions::download(&dir, model, &cancel, |have| progress(have as f64 / model.size as f64)).map(drop).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Any audio as the 16 kHz mono samples the models want.
async fn samples(tools: &Tools, dir: &Path, wav: Vec<u8>) -> Result<Vec<f32>, String> {
    let (src, raw) = (dir.join("in.wav"), dir.join("speech.raw"));
    tokio::fs::write(&src, &wav).await.map_err(|e| e.to_string())?;
    drop(wav);
    let mut args = engine::base_args();
    let rate = captions::RATE.to_string();
    let source = engine::path_arg(&src);
    args.extend(["-i", &source, "-ac", "1", "-ar", &rate, "-f", "f32le"].map(String::from));
    args.push(engine::path_arg(&raw));
    engine::run(&tools.ffmpeg, &args, &[&src, &raw]).await?;
    let bytes = tokio::fs::read(&raw).await.map_err(|e| e.to_string())?;
    Ok(captions::samples_from_f32le(&bytes))
}

/// Body: 32-bit float WAV. Headers `x-model` and `x-language` (none: find out).
#[tauri::command]
pub async fn speech_to_text(
    app: AppHandle,
    state: State<'_, AppState>,
    running: State<'_, Running>,
    request: Request<'_>,
) -> Result<Captions, String> {
    finish::stop(&app);
    let wav = raw_body(&request)?;
    let model = header(&request, "x-model").and_then(|id| captions::model(&id)).ok_or("Unknown speech model")?;
    let path = captions::installed(&model_dir()?, model).ok_or("The speech model is no longer there")?;
    let options = Options { language: header(&request, "x-language").filter(|l| !l.is_empty()), translate: false };
    let job = running.start()?;
    let cancel = job.cancel.clone();
    let tools = state.tools()?.clone();
    let scratch = Scratch(state.job_dir("speech")?);
    let samples = samples(&tools, &scratch.0, wav).await?;
    drop(scratch);
    let progress = progress_emitter(&app, "speech");
    progress(0.0);
    tauri::async_runtime::spawn_blocking(move || {
        captions::transcribe(&path, &samples, &options, &cancel, |p| progress(f64::from(p))).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Stop the download, transcription or separation that is running.
#[tauri::command]
pub fn stop_running(running: State<'_, Running>) {
    running.stop();
}

/// Ask where to save a text, then write it. Resolves to the file name, or null if cancelled.
#[tauri::command]
pub async fn save_text(window: tauri::WebviewWindow, name: String, extension: String, text: String) -> Result<Option<String>, String> {
    if !["txt", "srt"].contains(&extension.as_str()) {
        return Err("Unknown kind of text".into());
    }
    let name = format!("{}.{extension}", crate::commands::safe_stem(&format!("{name}.x"), "text"));
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut dialog = window.dialog().file().set_parent(&window).set_file_name(&name).add_filter(extension.to_uppercase(), &[&extension]);
    if let Some(dir) = dirs::document_dir() {
        dialog = dialog.set_directory(dir);
    }
    dialog.save_file(move |picked| drop(tx.send(picked)));
    let Some(dest) = rx.await.ok().flatten().and_then(|p| p.into_path().ok()) else { return Ok(None) };
    write_text(&dest, &text)?;
    Ok(Some(dest.file_name().unwrap_or_default().to_string_lossy().into_owned()))
}

/// Under another name first, so that nothing half-written is left in its place.
fn write_text(dest: &Path, text: &str) -> Result<(), String> {
    let part = dest.with_file_name(format!(".{}.part", uuid::Uuid::new_v4().simple()));
    std::fs::write(&part, text).and_then(|()| std::fs::rename(&part, dest)).map_err(|e| {
        let _ = std::fs::remove_file(&part);
        format!("could not save {}: {e}", dest.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_job_at_a_time_that_can_be_stopped() {
        let running = Running::default();
        running.stop();
        let job = running.start().unwrap();
        assert!(!job.cancel.load(Ordering::Relaxed));
        assert!(running.start().is_err());
        running.stop();
        assert!(job.cancel.load(Ordering::Relaxed));
        drop(job);
        assert!(!running.start().unwrap().cancel.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn audio_becomes_16_khz_mono() {
        let tools = Tools::resolve().expect("ffmpeg available for tests");
        let dir = tempfile::tempdir().unwrap();
        let tone = dir.path().join("t.wav");
        engine::generate_tone(&tools, &tone, 2.0, 440, 44100).await.unwrap();
        let samples = samples(&tools, dir.path(), std::fs::read(&tone).unwrap()).await.unwrap();
        assert!((samples.len() as i64 - 2 * captions::RATE as i64).abs() < 32, "{}", samples.len());
        let crossings = samples.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        assert!((878..=882).contains(&crossings), "{crossings}");
    }

    #[test]
    fn texts_replace_only_when_complete() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ä.srt");
        std::fs::write(&file, "old").unwrap();
        write_text(&file, "neu").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "neu");
        assert!(write_text(&dir.path().join("no/x.txt"), "x").is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
