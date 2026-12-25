//! FFmpeg / FFprobe engine (port of the Python `audio_engine.py`).
//!
//! Every external call is `tokio::process::Command` with an argument vector:
//! no shell is ever involved. Filtergraphs are built only from validated
//! numbers and fixed filter names, never from client-supplied text.

use serde::Serialize;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;

pub type Res<T> = Result<T, String>;

/// Progress callback, 0.0..=1.0.
pub type Progress<'a> = Option<&'a (dyn Fn(f64) + Send + Sync)>;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);
/// For formats that lose something anyway: higher rates only make larger files, or do not exist.
const LOSSY_MAX_RATE: u32 = 48_000;
/// What libopus takes per channel, in kbit/s.
const OPUS_MAX_BITRATE: u32 = 256;

pub const NO_FORMAT: &str = "The format must be one of WAV, MP3, FLAC, M4A, Opus";
pub const EFFECTS: &[&str] = &["normalize", "compressor", "eq", "noise_reduction", "speed", "reverse", "silence"];
pub const SAMPLE_RATES: &[u32] = &[22050, 32000, 44100, 48000, 88200, 96000];
pub const BITRATES: &[u32] = &[96, 128, 160, 192, 224, 256, 320];

#[derive(Clone, Debug)]
pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

impl Tools {
    pub fn resolve() -> Res<Tools> {
        let find = |n: &str| {
            crate::paths::resolve_tool(n).ok_or_else(|| {
                format!("'{n}' was not found. It should be bundled with the app, or install it (e.g. `brew install ffmpeg`).")
            })
        };
        Ok(Tools { ffmpeg: find("ffmpeg")?, ffprobe: find("ffprobe")? })
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct MediaInfo {
    pub duration: Option<f64>,
    pub sample_rate: u32,
    pub channels: u32,
    pub codec: String,
    pub container: String,
    pub tags: Tags,
}

/// What an export can carry about itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Tags {
    pub title: Option<String>,
    pub artist: Option<String>,
}

impl Tags {
    /// Free text from the page or a file: one line of a sensible length, or nothing.
    pub fn new(title: Option<&str>, artist: Option<&str>) -> Tags {
        let clean = |text: Option<&str>| {
            let line: String = text?.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
            let line: String = line.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(300).collect();
            (!line.is_empty()).then_some(line)
        };
        Tags { title: clean(title), artist: clean(artist) }
    }
}

pub struct ExportFormat {
    pub ext: &'static str,
    pub label: &'static str,
}

pub fn export_format(fmt: &str) -> Option<ExportFormat> {
    match fmt {
        "wav" => Some(ExportFormat { ext: "wav", label: "WAV" }),
        "mp3" => Some(ExportFormat { ext: "mp3", label: "MP3" }),
        "flac" => Some(ExportFormat { ext: "flac", label: "FLAC" }),
        "m4a" => Some(ExportFormat { ext: "m4a", label: "M4A (AAC)" }),
        "opus" => Some(ExportFormat { ext: "opus", label: "Opus" }),
        _ => None,
    }
}

/// Formats that `encode` mixes down to stereo.
pub fn stereo_at_most(fmt: &str) -> bool {
    matches!(fmt, "mp3" | "opus")
}

// ---------------------------------------------------------------------------
// Process helpers
// ---------------------------------------------------------------------------

fn command(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true); // a dropped/timed-out future also stops ffmpeg
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flashes
    cmd
}

fn tool_name(bin: &Path) -> String {
    bin.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "ffmpeg".into())
}

/// Last few stderr lines, with scratch paths reduced to file names.
fn error_tail(stderr: &[u8], scrub: &[&Path]) -> String {
    let mut text = String::from_utf8_lossy(stderr).into_owned();
    for p in scrub {
        if let Some(parent) = p.parent() {
            text = text.replace(&format!("{}{}", parent.display(), std::path::MAIN_SEPARATOR), "");
        }
    }
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    lines[lines.len().saturating_sub(3)..].join(" / ")
}

pub(crate) async fn run(bin: &Path, args: &[String], scrub: &[&Path]) -> Res<(Vec<u8>, Vec<u8>)> {
    let name = tool_name(bin);
    let output = tokio::time::timeout(DEFAULT_TIMEOUT, command(bin).args(args).output())
        .await
        .map_err(|_| format!("{name} timed out"))?
        .map_err(|e| format!("could not start {name}: {e}"))?;
    if !output.status.success() {
        let tail = error_tail(&output.stderr, scrub);
        return Err(if tail.is_empty() { format!("{name} exited with {}", output.status) } else { tail });
    }
    Ok((output.stdout, output.stderr))
}

/// Run ffmpeg with `-progress pipe:1`, reporting `out_time / total` as it goes.
pub(crate) async fn run_ffmpeg_progress(
    tools: &Tools,
    args: Vec<String>,
    total_secs: Option<f64>,
    progress: Progress<'_>,
    scrub: &[&Path],
) -> Res<()> {
    let mut full: Vec<String> = vec!["-progress".into(), "pipe:1".into(), "-nostats".into()];
    full.extend(args);
    let mut child = command(&tools.ffmpeg)
        .args(&full)
        .spawn()
        .map_err(|e| format!("could not start ffmpeg: {e}"))?;

    let stdout = child.stdout.take().ok_or("ffmpeg stdout unavailable")?;
    let stderr = child.stderr.take();
    // Drain stderr concurrently so a chatty ffmpeg can never block on a full pipe.
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut s) = stderr {
            let _ = s.read_to_end(&mut buf).await;
        }
        buf
    });

    let work = async {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let (Some(cb), Some(total)) = (progress, total_secs) {
                let value = line
                    .strip_prefix("out_time_us=")
                    .or_else(|| line.strip_prefix("out_time_ms="))
                    .and_then(|v| v.trim().parse::<f64>().ok());
                if let Some(us) = value {
                    if total > 0.0 {
                        cb((us / 1e6 / total).clamp(0.0, 1.0));
                    }
                }
            }
        }
        child.wait().await
    };
    let status = tokio::time::timeout(DEFAULT_TIMEOUT, work)
        .await
        .map_err(|_| "ffmpeg timed out".to_string())?
        .map_err(|e| e.to_string())?;
    let stderr = stderr_task.await.unwrap_or_default();
    if !status.success() {
        let tail = error_tail(&stderr, scrub);
        return Err(if tail.is_empty() { format!("ffmpeg exited with {status}") } else { tail });
    }
    if let Some(cb) = progress {
        cb(1.0);
    }
    Ok(())
}

pub(crate) fn s<T: ToString>(v: T) -> String {
    v.to_string()
}

pub(crate) fn base_args() -> Vec<String> {
    ["-nostdin", "-hide_banner", "-v", "error", "-y"].iter().map(s).collect()
}

pub(crate) fn path_arg(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

// ---------------------------------------------------------------------------
// Probe / decode / encode
// ---------------------------------------------------------------------------

pub async fn probe(tools: &Tools, path: &Path) -> Res<MediaInfo> {
    let args = vec![
        s("-v"), s("error"),
        s("-select_streams"), s("a:0"),
        s("-show_entries"), s("stream=codec_name,sample_rate,channels,duration:stream_tags:format=duration,format_name:format_tags"),
        s("-of"), s("json"),
        path_arg(path),
    ];
    let (out, _) = run(&tools.ffprobe, &args, &[path])
        .await
        .map_err(|e| format!("Unsupported or unreadable media file: {}", e.rsplit(": ").next().unwrap_or(&e)))?;
    let data: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
    let stream = data["streams"].get(0).ok_or("No audio stream found in this file.")?;
    let fmt = &data["format"];
    let as_f64 = |v: &Value| v.as_str().and_then(|x| x.parse::<f64>().ok()).or_else(|| v.as_f64());
    let as_u32 = |v: &Value| as_f64(v).map(|x| x as u32).or_else(|| v.as_u64().map(|x| x as u32)).unwrap_or(0);
    // Ogg files have them on the stream, and FLAC writes them in capitals.
    let tag = |name: &str| {
        let found = [&fmt["tags"], &stream["tags"]].into_iter().filter_map(Value::as_object).flatten();
        found.filter(|(k, _)| k.eq_ignore_ascii_case(name)).find_map(|(_, v)| v.as_str())
    };
    Ok(MediaInfo {
        duration: as_f64(&stream["duration"]).or_else(|| as_f64(&fmt["duration"])),
        sample_rate: as_u32(&stream["sample_rate"]),
        channels: as_u32(&stream["channels"]),
        codec: stream["codec_name"].as_str().unwrap_or("unknown").to_string(),
        container: fmt["format_name"].as_str().unwrap_or("unknown").to_string(),
        tags: Tags::new(tag("title"), tag("artist")),
    })
}

/// Decode the first audio stream of any media file to 32-bit float WAV,
/// keeping the native sample rate and channel layout.
pub async fn decode_to_wav(tools: &Tools, src: &Path, dst: &Path, total: Option<f64>, progress: Progress<'_>) -> Res<()> {
    let mut args = base_args();
    args.extend([
        s("-i"), path_arg(src),
        s("-map"), s("0:a:0"), s("-vn"), s("-sn"), s("-dn"),
        s("-map_metadata"), s("-1"),
        s("-c:a"), s("pcm_f32le"),
        s("-f"), s("wav"),
        path_arg(dst),
    ]);
    run_ffmpeg_progress(tools, args, total, progress, &[src, dst]).await
}

/// Mix any channel layout down to stereo, as `encode` does for MP3 and Opus.
pub async fn downmix(tools: &Tools, src: &Path, dst: &Path) -> Res<()> {
    let mut args = base_args();
    args.extend([s("-i"), path_arg(src), s("-ac"), s("2"), s("-c:a"), s("pcm_f32le"), s("-f"), s("wav"), path_arg(dst)]);
    run_ffmpeg_progress(tools, args, None, None, &[src, dst]).await
}

#[derive(Clone, Debug)]
pub struct EncodeOptions {
    pub format: String,
    pub bit_depth: u32,
    pub bitrate: u32,
    pub sample_rate: Option<u32>,
    pub tags: Tags,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        EncodeOptions::of("wav")
    }
}

impl EncodeOptions {
    /// Simple Mode defaults: WAV/FLAC 24-bit, MP3 320, AAC 256 and Opus 160 kbps, native rate.
    pub fn of(format: &str) -> Self {
        let bitrate = match format {
            "m4a" => 256,
            "opus" => 160,
            _ => 320,
        };
        EncodeOptions { format: format.into(), bit_depth: 24, bitrate, sample_rate: None, tags: Tags::default() }
    }
}

pub async fn encode(tools: &Tools, src_wav: &Path, dst: &Path, o: &EncodeOptions, progress: Progress<'_>) -> Res<()> {
    if export_format(&o.format).is_none() {
        return Err(format!("Unsupported export format: {}", o.format));
    }
    if let Some(sr) = o.sample_rate {
        if !SAMPLE_RATES.contains(&sr) {
            return Err(format!("Unsupported sample rate: {sr}"));
        }
    }
    let info = probe(tools, src_wav).await?;
    let mut args = base_args();
    args.extend([s("-i"), path_arg(src_wav)]);
    let mut out_rate = o.sample_rate;

    match o.format.as_str() {
        "wav" => {
            let codec = match o.bit_depth {
                16 => "pcm_s16le",
                24 => "pcm_s24le",
                32 => "pcm_f32le",
                _ => return Err("WAV bit depth must be 16, 24 or 32 (float)".into()),
            };
            args.extend([s("-c:a"), s(codec), s("-f"), s("wav")]);
        }
        "flac" => {
            match o.bit_depth {
                16 => args.extend([s("-c:a"), s("flac"), s("-sample_fmt"), s("s16")]),
                24 => args.extend([s("-c:a"), s("flac"), s("-sample_fmt"), s("s32"), s("-bits_per_raw_sample"), s("24")]),
                _ => return Err("FLAC bit depth must be 16 or 24".into()),
            }
            args.extend([s("-compression_level"), s("8"), s("-f"), s("flac")]);
        }
        _ => {
            if !BITRATES.contains(&o.bitrate) {
                return Err(format!("The bitrate must be one of {BITRATES:?}"));
            }
            let (codec, container, bitrate) = match o.format.as_str() {
                "m4a" => ("aac", "ipod", o.bitrate),
                "opus" => ("libopus", "opus", o.bitrate.min(OPUS_MAX_BITRATE * info.channels.clamp(1, 2))),
                _ => ("libmp3lame", "mp3", o.bitrate),
            };
            args.extend([s("-c:a"), s(codec), s("-b:a"), format!("{bitrate}k")]);
            if out_rate.unwrap_or(info.sample_rate) > LOSSY_MAX_RATE || o.format == "opus" {
                out_rate = Some(LOSSY_MAX_RATE); // Opus is always 48 kHz
            }
            if info.channels > 2 && stereo_at_most(&o.format) {
                args.extend([s("-ac"), s("2")]);
            }
            args.extend([s("-f"), s(container)]);
            if o.format == "m4a" {
                args.extend([s("-movflags"), s("+faststart")]);
            }
        }
    }
    for (key, value) in [("title", &o.tags.title), ("artist", &o.tags.artist)] {
        if let Some(value) = value {
            args.extend([s("-metadata"), format!("{key}={value}")]);
        }
    }
    if let Some(r) = out_rate {
        args.extend([s("-ar"), r.to_string()]);
    }
    args.push(path_arg(dst));
    run_ffmpeg_progress(tools, args, info.duration, progress, &[src_wav, dst]).await
}

// ---------------------------------------------------------------------------
// Effects (Advanced Mode)
// ---------------------------------------------------------------------------

fn num(p: &Map<String, Value>, key: &str, default: f64, lo: f64, hi: f64) -> f64 {
    let v = match p.get(key) {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(default),
        Some(Value::String(t)) => t.trim().parse().unwrap_or(default),
        _ => default,
    };
    if v.is_finite() { v.clamp(lo, hi) } else { default }
}

fn flag(p: &Map<String, Value>, key: &str) -> bool {
    match p.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() == Some(1.0),
        Some(Value::String(t)) => matches!(t.as_str(), "1" | "true" | "on"),
        _ => false,
    }
}

fn text<'a>(p: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    p.get(key).and_then(Value::as_str)
}

fn db_to_lin(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

/// Overall sample peak in dBFS (`None` for digital silence).
pub async fn measure_peak_db(tools: &Tools, path: &Path) -> Res<Option<f64>> {
    let args = vec![
        s("-nostdin"), s("-hide_banner"), s("-nostats"), s("-v"), s("info"),
        s("-i"), path_arg(path),
        s("-af"), s("astats=measure_perchannel=none:measure_overall=Peak_level"),
        s("-f"), s("null"), s("-"),
    ];
    let (_, err) = run(&tools.ffmpeg, &args, &[path]).await?;
    let log = String::from_utf8_lossy(&err);
    let value = log
        .lines()
        .filter_map(|l| l.split("Peak level dB:").nth(1))
        .map(str::trim)
        .next_back();
    Ok(match value {
        Some(v) if !v.contains("inf") => v.parse::<f64>().ok(),
        _ => None,
    })
}

/// Build the `-af` filtergraph for an effect; `None` means "no-op".
pub async fn build_effect_filter(
    tools: &Tools,
    effect: &str,
    p: &Map<String, Value>,
    src: &Path,
    info: &MediaInfo,
) -> Res<Option<String>> {
    let sr = if info.sample_rate > 0 { info.sample_rate } else { 48_000 } as f64;
    let nyquist = sr / 2.0 * 0.98;

    Ok(match effect {
        "normalize" => {
            let gain = if text(p, "mode") == Some("amplify") {
                num(p, "gain_db", 0.0, -60.0, 60.0)
            } else {
                let target = num(p, "target_db", -1.0, -60.0, 0.0);
                match measure_peak_db(tools, src).await? {
                    Some(peak) => target - peak,
                    None => return Ok(None),
                }
            };
            (gain.abs() > 1e-4).then(|| format!("volume={gain:.4}dB"))
        }
        "compressor" => {
            let threshold = db_to_lin(num(p, "threshold_db", -18.0, -60.0, 0.0)).max(0.000_976_563);
            let ratio = num(p, "ratio", 4.0, 1.0, 20.0);
            let attack = num(p, "attack_ms", 20.0, 0.01, 2000.0);
            let release = num(p, "release_ms", 250.0, 0.01, 9000.0);
            let makeup = db_to_lin(num(p, "makeup_db", 0.0, 0.0, 36.0));
            Some(format!(
                "acompressor=threshold={threshold:.6}:ratio={ratio:.3}:attack={attack:.3}:release={release:.3}:makeup={makeup:.4}:knee=2.8"
            ))
        }
        "eq" => {
            let mut chain: Vec<String> = Vec::new();
            if flag(p, "highpass") {
                chain.push(format!("highpass=f={:.2}:poles=2", num(p, "highpass_hz", 80.0, 10.0, 5000.0).min(nyquist)));
            }
            let bass = num(p, "bass_db", 0.0, -24.0, 24.0);
            if bass.abs() > 0.01 {
                chain.push(format!("bass=g={bass:.2}:f={:.2}:t=s:w=0.5", num(p, "bass_hz", 100.0, 20.0, 500.0)));
            }
            let mid = num(p, "mid_db", 0.0, -24.0, 24.0);
            if mid.abs() > 0.01 {
                let hz = num(p, "mid_hz", 1000.0, 100.0, 12000.0).min(nyquist);
                let q = num(p, "mid_q", 1.0, 0.1, 10.0);
                chain.push(format!("equalizer=f={hz:.2}:t=q:w={q:.3}:g={mid:.2}"));
            }
            let treble = num(p, "treble_db", 0.0, -24.0, 24.0);
            if treble.abs() > 0.01 {
                let hz = num(p, "treble_hz", 8000.0, 1000.0, 20000.0).min(nyquist);
                chain.push(format!("treble=g={treble:.2}:f={hz:.2}:t=s:w=0.5"));
            }
            if flag(p, "lowpass") {
                chain.push(format!("lowpass=f={:.2}:poles=2", num(p, "lowpass_hz", 16000.0, 200.0, 22000.0).min(nyquist)));
            }
            (!chain.is_empty()).then(|| chain.join(","))
        }
        "noise_reduction" => {
            let strength = num(p, "strength_db", 12.0, 0.01, 97.0);
            let floor = num(p, "noise_floor_db", -50.0, -80.0, -20.0);
            Some(format!("afftdn=nr={strength:.2}:nf={floor:.1}:tn=0"))
        }
        "speed" => {
            let factor = num(p, "factor", 1.0, 0.5, 2.0);
            if (factor - 1.0).abs() < 1e-4 {
                return Ok(None);
            }
            let shifted = ((sr * factor).round() as u32).max(1000);
            let sr = sr as u32;
            match text(p, "mode").unwrap_or("speed") {
                "tempo" => Some(format!("atempo={factor:.5}")), // length changes, pitch kept
                "pitch" => Some(format!("asetrate={shifted},aresample={sr},atempo={:.5}", 1.0 / factor)), // pitch only
                _ => Some(format!("asetrate={shifted},aresample={sr}")), // tape-style: both change
            }
        }
        "reverse" => Some("areverse".into()),
        "silence" => Some("volume=0".into()),
        other => return Err(format!("Unknown effect: {other}")),
    })
}

/// Run an effect over a 32-bit float WAV, producing a 32-bit float WAV.
pub async fn apply_effect(
    tools: &Tools,
    src: &Path,
    dst: &Path,
    effect: &str,
    params: &Map<String, Value>,
    progress: Progress<'_>,
) -> Res<()> {
    if !EFFECTS.contains(&effect) {
        return Err(format!("Effect must be one of {}", EFFECTS.join(", ")));
    }
    let info = probe(tools, src).await?;
    let graph = build_effect_filter(tools, effect, params, src, &info).await?;
    let mut args = base_args();
    args.extend([s("-i"), path_arg(src)]);
    if let Some(g) = graph {
        args.extend([s("-af"), g]);
    }
    args.extend([s("-c:a"), s("pcm_f32le"), s("-f"), s("wav"), path_arg(dst)]);
    run_ffmpeg_progress(tools, args, info.duration, progress, &[src, dst]).await
}

pub async fn generate_silence(tools: &Tools, dst: &Path, duration: f64, sample_rate: u32, channels: u32) -> Res<()> {
    let layout = if channels == 1 { "mono" } else { "stereo" };
    let mut args = base_args();
    args.extend([
        s("-f"), s("lavfi"),
        s("-i"), format!("anullsrc=r={sample_rate}:cl={layout}"),
        s("-t"), format!("{duration:.6}"),
    ]);
    if channels > 2 {
        args.extend([s("-ac"), channels.to_string()]);
    }
    args.extend([s("-c:a"), s("pcm_f32le"), s("-f"), s("wav"), path_arg(dst)]);
    run(&tools.ffmpeg, &args, &[dst]).await.map(|_| ())
}

pub async fn version(tools: &Tools) -> Res<String> {
    let (out, _) = run(&tools.ffmpeg, &[s("-hide_banner"), s("-version")], &[]).await?;
    Ok(String::from_utf8_lossy(&out).lines().next().unwrap_or("unknown").to_string())
}

/// Test tone for self-tests: stereo sine via lavfi.
pub async fn generate_tone(tools: &Tools, dst: &Path, secs: f64, hz: u32, sample_rate: u32) -> Res<()> {
    let mut args = base_args();
    args.extend([
        s("-f"), s("lavfi"),
        s("-i"), format!("sine=frequency={hz}:sample_rate={sample_rate}:duration={secs}"),
        s("-ac"), s("2"),
        s("-c:a"), s("pcm_f32le"), s("-f"), s("wav"), path_arg(dst),
    ]);
    run(&tools.ffmpeg, &args, &[dst]).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scratch() -> PathBuf {
        let d = std::env::temp_dir().join(format!("ae-engine-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn params(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    #[tokio::test]
    async fn full_pipeline() {
        let tools = Tools::resolve().expect("ffmpeg available for tests");
        let dir = scratch();
        let tone = dir.join("tone.wav");
        generate_tone(&tools, &tone, 2.0, 440, 44100).await.unwrap();
        let info = probe(&tools, &tone).await.unwrap();
        assert_eq!((info.sample_rate, info.channels), (44100, 2));

        // decode an MP3 back to float WAV, with progress callbacks
        let mp3 = dir.join("tone.mp3");
        encode(&tools, &tone, &mp3, &EncodeOptions { format: "mp3".into(), bitrate: 128, ..Default::default() }, None)
            .await
            .unwrap();
        let decoded = dir.join("decoded.wav");
        let seen = std::sync::Mutex::new(Vec::new());
        let cb = |p: f64| seen.lock().unwrap().push(p);
        decode_to_wav(&tools, &mp3, &decoded, Some(2.0), Some(&cb)).await.unwrap();
        assert_eq!(probe(&tools, &decoded).await.unwrap().codec, "pcm_f32le");
        assert_eq!(*seen.lock().unwrap().last().unwrap(), 1.0);

        // normalize to -1 dB
        let norm = dir.join("norm.wav");
        apply_effect(&tools, &tone, &norm, "normalize", &params(json!({"target_db": -1.0})), None).await.unwrap();
        let peak = measure_peak_db(&tools, &norm).await.unwrap().unwrap();
        assert!((peak + 1.0).abs() < 0.01, "peak {peak}");

        // speed x2 halves the length
        let fast = dir.join("fast.wav");
        apply_effect(&tools, &tone, &fast, "speed", &params(json!({"mode": "speed", "factor": 2})), None).await.unwrap();
        let d = probe(&tools, &fast).await.unwrap().duration.unwrap();
        assert!((d - 1.0).abs() < 0.02, "duration {d}");

        // every other effect runs
        for (fx, p) in [
            ("compressor", json!({"threshold_db": -30, "ratio": 6})),
            ("eq", json!({"bass_db": 6, "mid_db": -3, "treble_db": 2, "highpass": true, "lowpass": true})),
            ("noise_reduction", json!({"strength_db": 20})),
            ("reverse", json!({})),
            ("silence", json!({})),
        ] {
            let out = dir.join(format!("{fx}.wav"));
            apply_effect(&tools, &tone, &out, fx, &params(p), None).await.unwrap_or_else(|e| panic!("{fx}: {e}"));
        }
        assert!(measure_peak_db(&tools, &dir.join("silence.wav")).await.unwrap().is_none());
        assert!(apply_effect(&tools, &tone, &dir.join("x.wav"), "evil", &Map::new(), None).await.is_err());

        // exports
        for (fmt, depth) in [("wav", 16), ("wav", 32), ("flac", 16), ("flac", 24)] {
            let out = dir.join(format!("out{depth}.{fmt}"));
            encode(&tools, &tone, &out, &EncodeOptions { format: fmt.into(), bit_depth: depth, ..Default::default() }, None)
                .await
                .unwrap();
        }
        for format in ["wav", "flac", "mp3", "m4a", "opus"] {
            // Texts that ffmpeg could take for something else stay texts.
            let tags = Tags::new(Some("-i ‘a=b’;\n\u{0}Ü #1"), Some(" Zoë & Söhne "));
            assert_eq!(tags.title.as_deref(), Some("-i ‘a=b’; Ü #1"));
            for rate in [None, Some(44100), Some(96000)] {
                let out = dir.join(format!("tagged.{format}"));
                encode(&tools, &tone, &out, &EncodeOptions { sample_rate: rate, tags: tags.clone(), ..EncodeOptions::of(format) }, None)
                    .await
                    .unwrap_or_else(|e| panic!("{format}: {e}"));
                let info = probe(&tools, &out).await.unwrap();
                assert_eq!(info.tags, tags, "{format}");
                assert!((info.duration.unwrap() - 2.0).abs() < 0.06, "{format} {:?}", info.duration);
                let wanted = if format == "opus" || (rate == Some(96000) && ["mp3", "m4a"].contains(&format)) { 48000 } else { rate.unwrap_or(44100) };
                assert_eq!(info.sample_rate, wanted, "{format}");
            }
        }
        assert_eq!(Tags::new(Some(" \n"), None), Tags::default());
        // One channel to eight, at every bitrate offered.
        let samples = crate::wav::read(&std::fs::read(&tone).unwrap()).unwrap().channels.remove(0);
        for channels in 1..=8 {
            let wide = dir.join("wide.wav");
            std::fs::write(&wide, crate::wav::write(&vec![samples.clone(); channels], 44100)).unwrap();
            for (format, bitrate) in [("m4a", 96), ("m4a", 320), ("opus", 96), ("opus", 320)] {
                let out = dir.join(format!("wide.{format}"));
                encode(&tools, &wide, &out, &EncodeOptions { bitrate, ..EncodeOptions::of(format) }, None)
                    .await
                    .unwrap_or_else(|e| panic!("{format} with {channels} channels: {e}"));
                let got = probe(&tools, &out).await.unwrap().channels as usize;
                assert_eq!(got, if format == "opus" { channels.min(2) } else { channels }, "{format}");
            }
        }

        let resampled = dir.join("r.mp3");
        encode(&tools, &tone, &resampled, &EncodeOptions { format: "mp3".into(), sample_rate: Some(48000), ..Default::default() }, None)
            .await
            .unwrap();
        assert_eq!(probe(&tools, &resampled).await.unwrap().sample_rate, 48000);
        assert!(encode(&tools, &tone, &dir.join("bad.wav"), &EncodeOptions { bit_depth: 12, ..Default::default() }, None)
            .await
            .is_err());

        // silence generator
        let sil = dir.join("sil.wav");
        generate_silence(&tools, &sil, 1.5, 48000, 2).await.unwrap();
        let si = probe(&tools, &sil).await.unwrap();
        assert_eq!((si.sample_rate, si.channels), (48000, 2));

        // unreadable input gives a friendly error without the scratch path
        let junk = dir.join("junk.txt");
        std::fs::write(&junk, b"not audio").unwrap();
        let err = probe(&tools, &junk).await.unwrap_err();
        assert!(err.starts_with("Unsupported or unreadable media file"), "{err}");
        assert!(!err.contains(&dir.display().to_string()), "{err}");

        std::fs::remove_dir_all(dir).unwrap();
    }
}
