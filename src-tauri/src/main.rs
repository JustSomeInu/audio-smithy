// No console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Audio Smithy — Tauri v2 shell around the `frontend/` UI.
//!
//!   minimalist-audio-editor                       open the editor
//!   minimalist-audio-editor --self-test [FILE]    headless engine check (CI)
//!   minimalist-audio-editor --ui-self-test [FILE] open the UI, run the JS
//!                                                 bridge self-test, then exit

mod batch;
#[allow(dead_code)] // shared with other apps, this one does not need all of it
mod captions;
mod commands;
mod denoise;
mod engine;
mod finish;
#[cfg(test)]
mod language_tests;
mod loudness;
mod open;
mod paths;
mod prefs;
mod record;
mod recovery;
mod report;
mod separate;
mod speech;
#[allow(dead_code)] // shared with other apps, this one does not need all of it
mod suite;
mod update;
mod wav;
mod window;

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::{Manager, RunEvent};

fn flag_value(args: &[String], flag: &str) -> Option<Option<PathBuf>> {
    let i = args.iter().position(|a| a == flag)?;
    Some(args.get(i + 1).filter(|v| !v.starts_with("--")).map(PathBuf::from))
}

/// Print a JSON report and optionally write it to a file (GUI-subsystem
/// Windows builds have no stdout, so CI reads the file).
/// Returns false if the report file could not be written.
pub fn write_report(path: Option<&Path>, report: &Value) -> bool {
    let text = serde_json::to_string_pretty(report).unwrap_or_default();
    println!("{text}");
    match path {
        Some(p) => std::fs::write(p, &text)
            .map_err(|e| eprintln!("could not write report {}: {e}", p.display()))
            .is_ok(),
        None => true,
    }
}

/// `--ui-self-test`: set once a passing report has been written. The process
/// may only exit 0 in that mode when this is true.
pub static UI_SELF_TEST_PASSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `--self-test`: exercise the bundled ffmpeg/ffprobe end to end, no window.
fn headless_self_test(report_path: Option<PathBuf>) -> i32 {
    let report = tauri::async_runtime::block_on(async {
        let mut r = json!({ "ok": false, "version": env!("CARGO_PKG_VERSION") });
        let outcome: Result<(), String> = async {
            let tools = engine::Tools::resolve()?;
            let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
            r["ffmpeg"] = json!(tools.ffmpeg.display().to_string());
            r["ffprobe"] = json!(tools.ffprobe.display().to_string());
            r["sidecar"] = json!(exe_dir.is_some_and(|d| tools.ffmpeg.starts_with(&d) && tools.ffprobe.starts_with(&d)));
            r["ffmpeg_version"] = json!(engine::version(&tools).await?);

            let dir = paths::new_session_dir().map_err(|e| e.to_string())?;
            let result = async {
                let tone = dir.join("tone.wav");
                engine::generate_tone(&tools, &tone, 1.0, 440, 44100).await?;
                let mp3 = dir.join("tone.mp3");
                let opts = engine::EncodeOptions { format: "mp3".into(), ..Default::default() };
                engine::encode(&tools, &tone, &mp3, &opts, None).await?;
                let decoded = dir.join("decoded.wav");
                engine::decode_to_wav(&tools, &mp3, &decoded, Some(1.0), None).await?;
                let norm = dir.join("norm.wav");
                let p = json!({ "target_db": -1.0 }).as_object().cloned().unwrap_or_default();
                engine::apply_effect(&tools, &decoded, &norm, "normalize", &p, None).await?;
                let peak = engine::measure_peak_db(&tools, &norm).await?.unwrap_or(f64::NEG_INFINITY);
                r["normalized_peak_db"] = json!((peak * 100.0).round() / 100.0);
                if (peak + 1.0).abs() > 0.05 {
                    return Err(format!("normalize produced {peak} dB"));
                }
                Ok(())
            }
            .await;
            let _ = std::fs::remove_dir_all(&dir);
            result
        }
        .await;
        match outcome {
            Ok(()) => r["ok"] = json!(true),
            Err(e) => r["error"] = json!(e),
        }
        r
    });
    let written = write_report(report_path.as_deref(), &report);
    if written && report["ok"].as_bool() == Some(true) { 0 } else { 1 }
}

/// Lets the other apps of the suite offer to send files here.
fn register() {
    if cfg!(debug_assertions) {
        return;
    }
    if let Some(dir) = dirs::config_dir() {
        let _ = suite::register(&dir.join(suite::DIR), "audio-editor", "Audio Smithy", env!("CARGO_PKG_VERSION"), batch::EXTENSIONS);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(path) = flag_value(&args, "--self-test") {
        std::process::exit(headless_self_test(path));
    }
    let ui_self_test = flag_value(&args, "--ui-self-test");
    let ui_self_test_report = ui_self_test.clone();

    let session = paths::new_session_dir().expect("could not create a scratch folder in the user cache directory");
    let state = commands::AppState::new(session.clone(), paths::config_dir(), ui_self_test.clone());

    let recovery = state.recovery.clone();
    let session_for_test = session.clone();
    let testing = ui_self_test.is_some();
    let mut builder = tauri::Builder::default();
    if !testing {
        // The self-test neither meets the user's running copy nor their window's place.
        builder = builder
            .plugin(tauri_plugin_single_instance::init(|app, args, cwd| open::second_copy(app, &args, &cwd)))
            .plugin(window::check_saved())
            .plugin(window::state());
    }
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri::plugin::Builder::<tauri::Wry>::new("language").js_init_script(suite::language_script(dirs::config_dir().map(|d| d.join(suite::DIR)))).build())
        .manage(state)
        .manage(open::Opened::default())
        .manage(speech::Running::default())
        .manage(finish::Countdown::new(Duration::from_secs(1), suite::sleep_now))
        .invoke_handler(tauri::generate_handler![
            commands::newer_version,
            commands::open_download_page,
            commands::health,
            commands::import_audio,
            commands::take_opened,
            commands::choose_files,
            commands::import_opened,
            commands::get_audio,
            commands::export_audio,
            commands::pick_export_folder,
            commands::export_section,
            commands::apply_effect,
            commands::learn_noise,
            commands::reduce_noise,
            commands::measure_loudness,
            commands::normalize_loudness,
            commands::discard_audio,
            commands::generate_silence,
            commands::recovery_list,
            commands::recovery_open,
            commands::recovery_read_audio,
            commands::recovery_write_audio,
            commands::recovery_save,
            commands::recovery_prune,
            commands::recovery_discard,
            commands::recovery_clear,
            commands::recovery_release,
            commands::list_microphones,
            commands::record_start,
            commands::record_gain,
            commands::record_ended,
            commands::record_stop,
            commands::recording_read,
            commands::recordings_left,
            commands::recording_claim,
            commands::recording_discard,
            commands::pick_batch_folder,
            commands::scan_batch,
            commands::convert_batch_file,
            commands::cancel_batch,
            speech::speech_info,
            speech::speech_download,
            speech::speech_to_text,
            speech::stop_running,
            speech::save_text,
            separate::separate_info,
            separate::separate_download,
            separate::separate_voice,
            commands::work_ended,
            commands::cancel_sleep,
            commands::error_report,
            commands::get_preferences,
            commands::set_preferences,
            commands::self_test_report,
        ])
        .setup(move |app| {
            window::show(app.handle());
            if !testing {
                open::first_copy(app.handle());
                register();
            }
            if let Some(report) = ui_self_test.clone() {
                let handle = app.handle().clone();
                let opts = json!({ "exportPath": session_for_test.join("selftest.mp3").display().to_string() });
                tauri::async_runtime::spawn(async move {
                    // give the page time to load, then start the in-page test
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    if let Some(w) = handle.get_webview_window("main") {
                        let _ = w.eval(format!("window.__AE_SELFTEST__ && window.__AE_SELFTEST__({opts})"));
                    }
                    // watchdog: never hang CI
                    tokio::time::sleep(Duration::from_secs(120)).await;
                    if !UI_SELF_TEST_PASSED.load(std::sync::atomic::Ordering::SeqCst) {
                        write_report(report.as_deref(), &json!({ "ok": false, "error": "ui self-test timed out" }));
                    }
                    handle.exit(1);
                });
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building the Tauri application");

    let self_test_mode = ui_self_test_report.is_some();
    // Windows ends the app without asking when it shuts down or restarts for an update. That is
    // no decision to throw the work away. macOS never announces the request, not even for ⌘Q.
    let mut quit = cfg!(target_os = "macos");
    app.run(move |app, event| {
        if let RunEvent::ExitRequested { .. } = event {
            quit = true;
        }
        #[cfg(target_os = "macos")]
        if let RunEvent::Opened { urls } = &event {
            open::urls(app, urls.clone());
        }
        if let RunEvent::Exit = event {
            app.state::<commands::AppState>().stop_batch();
            app.state::<speech::Running>().stop();
            recovery.close(quit);
            app.state::<commands::AppState>().recorder.close(quit);
            // Temporary WAVs never outlive the window.
            let _ = std::fs::remove_dir_all(&session);
            // Fail-safe: in --ui-self-test, any exit that is not a written,
            // passing report (window closed, webview gone, …) is a failure.
            if self_test_mode && !UI_SELF_TEST_PASSED.load(std::sync::atomic::Ordering::SeqCst) {
                if let Some(report) = &ui_self_test_report {
                    if !Path::exists(report.as_deref().unwrap_or(Path::new(""))) {
                        write_report(report.as_deref(), &json!({ "ok": false, "error": "app exited before the ui self-test reported" }));
                    }
                }
                std::process::exit(1);
            }
        }
    });
}
