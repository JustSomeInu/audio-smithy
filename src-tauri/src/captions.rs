//! Captions made on this computer: speech to text with Whisper (whisper.cpp).
//! Audio never leaves the machine; only a speech model is downloaded, once.
//!
//! Everything here blocks, so call it from a worker thread. The module knows
//! nothing about the app around it: audio comes in as 16 kHz mono samples and
//! timed text goes out. handbrake-gui uses the same file, unchanged.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest, Sha256};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState};

/// Samples per second the models work with.
pub const RATE: usize = 16_000;

/// Where the models come from: one fixed revision, so the files never change.
const SOURCE: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1";

/// A speech model. All of them know many languages; the tiny ones are left out
/// because they are poor at German.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Model {
    pub id: &'static str,
    pub name: &'static str,
    pub file: &'static str,
    /// Download size in bytes.
    pub size: u64,
    #[serde(skip)]
    pub sha256: &'static str,
    /// Whether it can translate to English.
    pub translates: bool,
}

pub const DEFAULT_MODEL: &str = "small";

pub const MODELS: [Model; 3] = [
    Model {
        id: "small",
        name: "Small",
        file: "ggml-small-q5_1.bin",
        size: 190_085_487,
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
        translates: true,
    },
    Model {
        id: "medium",
        name: "Medium",
        file: "ggml-medium-q5_0.bin",
        size: 539_212_467,
        sha256: "19fea4b380c3a618ec4723c3eef2eb785ffba0d0538cf43f8f235e7b3b34220f",
        translates: true,
    },
    Model {
        id: "large",
        name: "Large (turbo)",
        file: "ggml-large-v3-turbo-q5_0.bin",
        size: 574_041_195,
        sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
        translates: false,
    },
];

pub fn model(id: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.id == id)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Cancelled,
    Failed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Cancelled => f.write_str("Cancelled"),
            Error::Failed(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Failed(e.to_string())
    }
}

fn failed(message: impl Into<String>) -> Error {
    Error::Failed(message.into())
}

/// Set to stop a download or a transcription.
pub type Cancel = Arc<AtomicBool>;

fn stopped(cancel: &Cancel) -> Result<(), Error> {
    if cancel.load(Ordering::Relaxed) { Err(Error::Cancelled) } else { Ok(()) }
}

/// Whether this processor can run the models. Check it before offering a download.
pub fn supported() -> Result<(), Error> {
    #[cfg(target_arch = "x86_64")]
    {
        use std::is_x86_feature_detected as has;
        if !(has!("avx2") && has!("fma") && has!("f16c") && has!("bmi2")) {
            return Err(failed("Captions need a processor with AVX2 (most from 2013 on)."));
        }
    }
    Ok(())
}

// ------------------------------------------------------------------- models

/// Folder shared by the apps that make captions.
pub fn model_dir() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("forge-suite").join("whisper"))
}

/// Path of a model that is there. Its contents were checked when it was downloaded.
pub fn installed(dir: &Path, model: &Model) -> Option<PathBuf> {
    let path = dir.join(model.file);
    fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == model.size).then_some(path)
}

/// Download a model, or go on with a download that was interrupted. `progress` gets
/// the bytes that are there so far.
pub fn download(dir: &Path, model: &Model, cancel: &Cancel, progress: impl FnMut(u64)) -> Result<PathBuf, Error> {
    download_from(SOURCE, dir, model, cancel, progress)
}

/// Gives the lock back at once. Just closing the file is not enough while another thread is
/// starting a program, because that briefly holds a copy of the open file.
struct Locked(File);

impl Drop for Locked {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn download_from(source: &str, dir: &Path, model: &Model, cancel: &Cancel, mut progress: impl FnMut(u64)) -> Result<PathBuf, Error> {
    if let Some(path) = installed(dir, model) {
        return Ok(path);
    }
    fs::create_dir_all(dir)?;
    let part = dir.join(format!("{}.part", model.file));
    // Windows can only empty a file that is not opened for appending.
    let out = OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&part)?;
    // The other app may be downloading the same file.
    if out.try_lock().is_err() {
        return Err(failed("Another app is already downloading this speech model."));
    }
    let lock = Locked(out);
    let mut out = &lock.0;
    if installed(dir, model).is_some() {
        let _ = fs::remove_file(&part);
        return Ok(dir.join(model.file));
    }
    let mut have = out.metadata()?.len();
    if have > model.size {
        out.set_len(0)?;
        have = 0;
    }
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1 << 18];
    if have > 0 {
        // Windows lets only the locked file itself be read. Reading ends where writing goes on.
        loop {
            stopped(cancel)?;
            match out.read(&mut buffer)? {
                0 => break,
                n => hash.update(&buffer[..n]),
            }
        }
    }
    if have < model.size {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_recv_body(None)
            .build()
            .into();
        let mut request = agent.get(format!("{source}/{}", model.file));
        if have > 0 {
            request = request.header("Range", format!("bytes={have}-"));
        }
        let response = request.call().map_err(|e| failed(format!("The speech model could not be downloaded: {e}")))?;
        let resumed = response.status() == 206
            && response.headers().get("content-range").and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with(&format!("bytes {have}-")));
        if have > 0 && !resumed {
            out.set_len(0)?;
            out.rewind()?;
            have = 0;
            hash = Sha256::new();
        }
        let mut body = response.into_body().into_reader();
        progress(have);
        loop {
            stopped(cancel)?;
            let n = body.read(&mut buffer).map_err(|e| failed(format!("The download was interrupted: {e}")))?;
            if n == 0 {
                break;
            }
            have += n as u64;
            if have > model.size {
                break;
            }
            out.write_all(&buffer[..n])?;
            hash.update(&buffer[..n]);
            progress(have);
        }
        out.sync_all()?;
        if have < model.size {
            return Err(failed("The download was interrupted. Try again to continue it."));
        }
    }
    let sum: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    drop(lock);
    if have != model.size || sum != model.sha256 {
        let _ = fs::remove_file(&part);
        return Err(failed("The downloaded speech model is damaged and was removed. Try again."));
    }
    let path = dir.join(model.file);
    fs::rename(&part, &path)?;
    Ok(path)
}

// ---------------------------------------------------------------- languages

/// Languages that can be recognised, as `(code, English name)`, sorted by name.
pub fn languages() -> Vec<(&'static str, String)> {
    let title = |name: &str| {
        let mut c = name.chars();
        c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default()
    };
    let mut all: Vec<_> = (0..=whisper_rs::get_lang_max_id())
        .filter_map(|i| Some((whisper_rs::get_lang_str(i)?, title(whisper_rs::get_lang_str_full(i)?))))
        .collect();
    all.sort_by(|a, b| a.1.cmp(&b.1));
    all
}

/// The three-letter code that containers store for a subtitle track (`de` → `deu`).
/// Codes without an entry are passed on; players know most of them.
pub fn track_language(code: &str) -> &str {
    const CODES: [(&str, &str); 40] = [
        ("ar", "ara"), ("bg", "bul"), ("bs", "bos"), ("ca", "cat"), ("cs", "ces"), ("da", "dan"), ("de", "deu"), ("el", "ell"),
        ("en", "eng"), ("es", "spa"), ("et", "est"), ("fa", "fas"), ("fi", "fin"), ("fr", "fra"), ("he", "heb"), ("hi", "hin"),
        ("hr", "hrv"), ("hu", "hun"), ("id", "ind"), ("is", "isl"), ("it", "ita"), ("ja", "jpn"), ("ko", "kor"), ("lt", "lit"),
        ("lv", "lav"), ("nl", "nld"), ("no", "nor"), ("pl", "pol"), ("pt", "por"), ("ro", "ron"), ("ru", "rus"), ("sk", "slk"),
        ("sl", "slv"), ("sr", "srp"), ("sv", "swe"), ("th", "tha"), ("tr", "tur"), ("uk", "ukr"), ("vi", "vie"), ("zh", "zho"),
    ];
    CODES.iter().find(|(short, _)| *short == code).map_or(code, |(_, long)| long)
}

// ------------------------------------------------------------ transcription

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Spoken language (`de`, `en`, …); `None` detects it once for the whole file.
    pub language: Option<String>,
    /// Write the captions in English, whatever is spoken.
    pub translate: bool,
}

/// One caption: times in seconds, text of up to two lines.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Captions {
    /// Language of the text.
    pub language: String,
    /// Empty when no speech was found.
    pub cues: Vec<Cue>,
}

/// Raw 32-bit little-endian samples (ffmpeg's `f32le`).
pub fn samples_from_f32le(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

/// Turn speech into captions. `samples` are 16 kHz mono; `progress` gets 0 to 1.
pub fn transcribe(model: &Path, samples: &[f32], options: &Options, cancel: &Cancel, mut progress: impl FnMut(f32)) -> Result<Captions, Error> {
    supported()?;
    if let Some(l) = options.language.as_deref().filter(|l| whisper_rs::get_lang_id(l).is_none()) {
        return Err(failed(format!("Unknown language: {l}")));
    }
    stopped(cancel)?;
    let empty = |language: &str| Captions { language: language.into(), cues: Vec::new() };
    let (packed, joints) = shorten_silence(samples);
    if packed.len() < RATE / 5 {
        return Ok(empty(if options.translate { "en" } else { options.language.as_deref().unwrap_or("und") }));
    }

    whisper_rs::install_logging_hooks();
    let mut setup = WhisperContextParameters::default();
    setup.use_gpu(false);
    let context = WhisperContext::new_with_params(model, setup).map_err(|_| failed("The speech model could not be opened."))?;
    let mut state = context.create_state().map_err(|_| failed("Not enough memory for the speech model."))?;
    let threads = threads();
    let language = match &options.language {
        Some(l) => l.clone(),
        None => detect_language(&mut state, &packed, threads, cancel)?,
    };

    let pieces = pieces(&packed, &joints);
    let mut segments = Vec::new();
    for piece in &pieces {
        let mut p = FullParams::new(SamplingStrategy::BeamSearch { beam_size: 5, patience: -1.0 });
        p.set_n_threads(threads as i32);
        // Set for the whole file, so it cannot change on the way.
        p.set_language(Some(&language));
        p.set_translate(options.translate);
        p.set_token_timestamps(true);
        // Against made-up and repeated phrases: every piece stands on its own, and
        // sounds may be named. Without that, words are made up for music; the
        // names ("[Musik]") are taken out below.
        p.set_no_context(true);
        p.set_suppress_nst(false);
        p.set_suppress_blank(true);
        p.set_no_speech_thold(0.6);
        p.set_print_progress(false);
        p.set_print_realtime(false);
        p.set_print_special(false);
        p.set_print_timestamps(false);
        let flag = cancel.clone();
        // The library calls this through a pointer to a boxed closure.
        let abort: Box<dyn FnMut() -> bool> = Box::new(move || flag.load(Ordering::Relaxed));
        p.set_abort_callback_safe(abort);
        let done = state.full(p, &packed[piece.clone()]);
        stopped(cancel)?;
        done.map_err(|e| failed(format!("The speech could not be recognised: {e}")))?;
        let offset = piece.start as f64 / RATE as f64;
        let length = piece.len() as f64 / RATE as f64;
        segments.extend(read_segments(&state, context.token_eot(), offset, length));
        progress(piece.end as f32 / packed.len() as f32);
    }

    let text_language = if options.translate { "en" } else { language.as_str() };
    let words = drop_inventions(segments).into_iter().flat_map(|s| s.words).map(|mut w| {
        // An end right at a silence belongs before it.
        (w.start, w.end) = (original_time(&joints, w.start), original_time(&joints, w.end - 0.01).max(original_time(&joints, w.start)));
        w
    });
    let length = samples.len() as f64 / RATE as f64;
    Ok(Captions { language: text_language.into(), cues: build_cues(words.collect(), text_language, length) })
}

/// Parts of at most half a minute, which is what a model hears at once. They end
/// where a silence was, otherwise at the quietest moment, so no word is cut.
fn pieces(samples: &[f32], joints: &[Joint]) -> Vec<Range<usize>> {
    const MOST: usize = 29 * RATE;
    const LEAST: usize = 12 * RATE;
    const STEP: usize = RATE / 10;
    let mut out = Vec::new();
    let mut start = 0;
    while samples.len() - start > MOST {
        let (from, to) = (start + LEAST, start + MOST);
        let joint = joints.iter().map(|(at, _)| (at * RATE as f64) as usize).rfind(|at| (from..to).contains(at));
        let end = joint.unwrap_or_else(|| {
            let loud = |at: &usize| samples[*at..*at + 2 * STEP].iter().map(|s| s * s).sum::<f32>();
            let late = start + 20 * RATE;
            (late..to - 2 * STEP).step_by(STEP).min_by(|a, b| loud(a).total_cmp(&loud(b))).unwrap_or(late) + STEP
        });
        out.push(start..end);
        start = end;
    }
    out.push(start..samples.len());
    out
}

/// All but one core on larger machines, so that the computer stays usable.
fn threads() -> usize {
    match std::thread::available_parallelism().map_or(4, |n| n.get()) {
        n @ 1..=2 => n,
        n => (n - 1).min(8),
    }
}

/// Ask for the language at several places and add up the answers: a jingle or a
/// quote at the start must not decide for the whole file.
fn detect_language(state: &mut WhisperState, samples: &[f32], threads: usize, cancel: &Cancel) -> Result<String, Error> {
    const WINDOW: usize = 30 * RATE;
    let last = samples.len().saturating_sub(WINDOW);
    let mut starts = vec![0, last / 2, last];
    starts.dedup();
    let mut total: Vec<f32> = Vec::new();
    for start in starts {
        stopped(cancel)?;
        let window = &samples[start..samples.len().min(start + WINDOW)];
        state.pcm_to_mel(window, threads).map_err(|e| failed(format!("The language could not be detected: {e}")))?;
        let (_, chances) = state.lang_detect(0, threads).map_err(|e| failed(format!("The language could not be detected: {e}")))?;
        total.resize(chances.len(), 0.0);
        total.iter_mut().zip(chances).for_each(|(t, c)| *t += c);
    }
    let best = total.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map_or(0, |(i, _)| i);
    Ok(whisper_rs::get_lang_str(best as i32).unwrap_or("en").to_string())
}

/// One word (or part of one, in languages without spaces) with its times.
#[derive(Debug, Clone, PartialEq)]
struct Word {
    /// Includes the space before it, if there is one.
    text: String,
    start: f64,
    end: f64,
}

struct Spoken {
    words: Vec<Word>,
    /// How likely the model thought it was not speech at all, 0 to 1.
    no_speech: f32,
    /// How sure it was of the text, 0 to 1.
    sure: f32,
}

impl Spoken {
    fn text(&self) -> String {
        let all: String = self.words.iter().map(|w| w.text.as_str()).collect();
        all.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
    }
}

/// The segments of one piece that starts at `offset`. Times can lie past its end
/// (the model hears silence there) and are kept inside.
fn read_segments(state: &WhisperState, end_of_text: i32, offset: f64, length: f64) -> Vec<Spoken> {
    state
        .as_iter()
        .map(|segment| {
            let (mut words, mut bytes, mut span) = (Vec::new(), Vec::new(), None::<(f64, f64)>);
            let (mut sum, mut count) = (0.0, 0);
            for i in 0..segment.n_tokens() {
                let Some(token) = segment.get_token(i) else { continue };
                let Ok(part) = token.to_bytes() else { continue };
                // Special tokens such as time stamps follow the end-of-text one.
                if token.token_id() >= end_of_text {
                    continue;
                }
                let data = token.token_data();
                sum += data.p;
                count += 1;
                let time = |t: i64| offset + (t as f64 / 100.0).clamp(0.0, length);
                let (from, to) = (time(data.t0), time(data.t1.max(data.t0)));
                bytes.extend_from_slice(part);
                span = Some(span.map_or((from, to), |(a, b)| (a, b.max(to))));
                // A character can be spread over several tokens.
                if let (Ok(text), Some((start, end))) = (std::str::from_utf8(&bytes), span) {
                    words.push(Word { text: text.into(), start, end });
                    bytes.clear();
                    span = None;
                }
            }
            Spoken { words, no_speech: segment.no_speech_probability(), sure: if count > 0 { sum / count as f32 } else { 0.0 } }
        })
        .collect()
}

/// Leave out names of sounds: "[Musik]", "*Applaus*", "♪ la la ♪".
fn without_sounds(words: Vec<Word>) -> Vec<Word> {
    let text: String = words.iter().map(|w| w.text.as_str()).collect();
    if text.trim().starts_with('(') && text.trim().ends_with(')') {
        return Vec::new();
    }
    let mut closing = None;
    let mut out = words;
    for w in &mut out {
        w.text.retain(|c| match closing {
            Some(end) => {
                if c == end {
                    closing = None;
                }
                false
            }
            None => {
                closing = match c {
                    '[' => Some(']'),
                    '*' | '♪' => Some(c),
                    _ => None,
                };
                closing.is_none()
            }
        });
    }
    out
}

/// "SWR 2020" and the like, from subtitles of German television.
fn is_station_credit(text: &str) -> bool {
    let words: Vec<&str> = text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let year = |w: &&str| w.len() == 4 && (w.starts_with("20") || w.starts_with("19")) && w.bytes().all(|b| b.is_ascii_digit());
    words.len() <= 4 && ["swr", "wdr", "zdf", "ndr", "br", "ard", "mdr", "hr", "rbb", "orf", "srf"].contains(words.first().unwrap_or(&"")) && words.last().is_some_and(year)
}

/// Remove what Whisper is known to make up over music and noise: text it was
/// unsure of where it heard no speech, credits from the videos it was trained
/// on, and phrases repeated over and over.
fn drop_inventions(segments: Vec<Spoken>) -> Vec<Spoken> {
    const CREDITS: [&str; 8] = [
        "untertitel im auftrag des", "untertitelung im auftrag des", "untertitelung des zdf", "untertitelung. br", "untertitel der amara.org",
        "untertitel von stephanie geiges", "subtitles by the amara.org",
        "thanks for watching!",
    ];
    let mut out: Vec<Spoken> = Vec::new();
    let mut repeats = 0;
    for mut s in segments {
        s.words = without_sounds(s.words);
        let text = s.text();
        let short = text.chars().count() < 70;
        let credit = short && (CREDITS.iter().any(|c| text.starts_with(c)) || is_station_credit(&text));
        let noise = s.sure < 0.3 || (s.no_speech > 0.6 && s.sure < 0.5);
        if !text.chars().any(char::is_alphanumeric) || noise || credit {
            continue;
        }
        repeats = if out.last().is_some_and(|l| l.text() == text) { repeats + 1 } else { 0 };
        if repeats < 2 {
            out.push(s);
        }
    }
    out
}

// ----------------------------------------------------------------- silence

/// Where a silence was shortened: position in the shortened audio, and how much
/// was taken out up to there, in seconds.
type Joint = (f64, f64);

/// Silence this long is shortened …
const LONG_SILENCE: f64 = 2.0;
/// … to this much at either end.
const KEEP: f64 = 0.4;

/// Take most of every long silence out: nothing can be made up there, and it saves
/// time. The threshold follows the loudness of the recording and stays low, so
/// that quiet speech is kept.
fn shorten_silence(samples: &[f32]) -> (Vec<f32>, Vec<Joint>) {
    const FRAME: usize = RATE / 50;
    let levels: Vec<f32> = samples
        .chunks(FRAME)
        .map(|c| 10.0 * (c.iter().map(|s| s * s).sum::<f32>() / c.len() as f32 + 1e-12).log10())
        .collect();
    let mut sorted = levels.clone();
    sorted.sort_by(f32::total_cmp);
    let loud = sorted.get(sorted.len() * 95 / 100).copied().unwrap_or(-120.0);
    let limit = (loud - 38.0).clamp(-65.0, -50.0);

    let long = (LONG_SILENCE * 50.0) as usize;
    let keep = (KEEP * 50.0) as usize;
    let mut out = Vec::with_capacity(samples.len());
    let (mut joints, mut removed, mut at) = (Vec::new(), 0usize, 0usize);
    while at < levels.len() {
        let quiet = levels[at..].iter().take_while(|l| **l < limit).count();
        let run = quiet.max(1);
        let slice = |from: usize, to: usize| &samples[(from * FRAME).min(samples.len())..(to * FRAME).min(samples.len())];
        if quiet >= long {
            // Nothing at all is needed at the ends of the recording.
            let (head, tail) = (if at == 0 { 0 } else { keep }, if at + run == levels.len() { 0 } else { keep });
            out.extend_from_slice(slice(at, at + head));
            removed += slice(at + head, at + run - tail).len();
            joints.push((out.len() as f64 / RATE as f64, removed as f64 / RATE as f64));
            out.extend_from_slice(slice(at + run - tail, at + run));
        } else {
            out.extend_from_slice(slice(at, at + run));
        }
        at += run;
    }
    (out, joints)
}

/// Time in the original audio of a time in the shortened one.
fn original_time(joints: &[Joint], t: f64) -> f64 {
    let after = joints.partition_point(|(at, _)| *at <= t);
    t + after.checked_sub(1).map_or(0.0, |i| joints[i].1)
}

// -------------------------------------------------------------------- cues

const LINE: usize = 42;
const MAX_LENGTH: f64 = 7.0;
/// A pause this long starts a new caption.
const PAUSE: f64 = 1.2;
const MIN_LENGTH: f64 = 1.0;

/// Put words together to captions of at most two lines, ended at sentences and
/// pauses where possible.
fn build_cues(parts: Vec<Word>, language: &str, length: f64) -> Vec<Cue> {
    let spaceless = matches!(language, "zh" | "ja" | "yue" | "th" | "lo" | "km" | "my" | "bo");
    // Full-width characters are twice as wide.
    let line = if matches!(language, "zh" | "ja" | "yue" | "ko") { LINE / 2 } else { LINE };
    let mut words: Vec<Word> = Vec::new();
    for w in parts {
        match words.last_mut() {
            Some(last) if !spaceless && !w.text.starts_with(char::is_whitespace) => {
                last.text.push_str(&w.text);
                last.end = last.end.max(w.end);
            }
            _ => words.push(w),
        }
    }
    words.retain(|w| !w.text.trim().is_empty());

    let mut groups: Vec<Vec<Word>> = Vec::new();
    for w in words {
        let fits = groups.last().is_some_and(|g| {
            let (first, last) = (&g[0], &g[g.len() - 1]);
            let text: String = g.iter().chain([&w]).map(|w| w.text.as_str()).collect();
            let ended = last.text.ends_with(['.', '!', '?', '…', '。', '！', '？']) && text_of(g).chars().count() >= line / 2;
            w.start - last.end < PAUSE && w.end - first.start <= MAX_LENGTH && !ended && fits_two(text.trim(), line, spaceless)
        });
        match groups.last_mut() {
            Some(g) if fits => g.push(w),
            _ => groups.push(vec![w]),
        }
    }

    let mut cues: Vec<Cue> = groups
        .iter()
        .map(|g| Cue { start: g[0].start.max(0.0), end: g[g.len() - 1].end, text: if spaceless { halve(&text_of(g), line) } else { wrap(&text_of(g), line) } })
        .filter(|c| c.start < length)
        .collect();
    for i in 0..cues.len() {
        // Long enough to read, but never into the next one or past the end.
        let limit = cues.get(i + 1).map_or(length, |n| n.start).max(cues[i].start + 0.05);
        let end = cues[i].end.max(cues[i].start + MIN_LENGTH);
        cues[i].end = end.min(limit);
    }
    cues
}

fn text_of(words: &[Word]) -> String {
    words.iter().map(|w| w.text.as_str()).collect::<String>().trim().to_string()
}

fn fits_two(text: &str, line: usize, spaceless: bool) -> bool {
    if spaceless { text.chars().count() <= 2 * line } else { wrap(text, line).lines().count() <= 2 }
}

/// Two lines for languages without spaces to break at.
fn halve(text: &str, line: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= line {
        return text.to_string();
    }
    let (a, b) = chars.split_at(chars.len().div_ceil(2));
    format!("{}\n{}", a.iter().collect::<String>().trim_end(), b.iter().collect::<String>().trim_start())
}

/// Break text into lines of up to `line` characters, two of about the same length
/// if one is not enough. A word that is longer gets a line of its own.
fn wrap(text: &str, line: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let width = |w: &[&str]| w.iter().map(|x| x.chars().count() + 1).sum::<usize>().saturating_sub(1);
    let total = width(&words);
    if total <= line {
        return words.join(" ");
    }
    let even = (1..words.len()).filter(|i| width(&words[..*i]) <= line && width(&words[*i..]) <= line).min_by_key(|i| width(&words[..*i]).abs_diff(width(&words[*i..])));
    if let Some(i) = even {
        return format!("{}\n{}", words[..i].join(" "), words[i..].join(" "));
    }
    let mut lines: Vec<Vec<&str>> = vec![Vec::new()];
    for w in words {
        let last = lines.last_mut().expect("never empty");
        if last.is_empty() || width(last) + 1 + w.chars().count() <= line {
            last.push(w);
        } else {
            lines.push(vec![w]);
        }
    }
    lines.iter().map(|l| l.join(" ")).collect::<Vec<_>>().join("\n")
}

// --------------------------------------------------------------------- SRT

impl Captions {
    /// SubRip text (UTF-8).
    pub fn to_srt(&self) -> String {
        let time = |t: f64| {
            let ms = (t.max(0.0) * 1000.0).round() as u64;
            format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
        };
        let block = |(i, c): (usize, &Cue)| format!("{}\n{} --> {}\n{}\n\n", i + 1, time(c.start), time(c.end), c.text);
        self.cues.iter().enumerate().map(block).collect()
    }

    /// Write `name.srt` next to `video`; `name (2).srt` and so on if there is
    /// one already. Returns the new file.
    pub fn save_next_to(&self, video: &Path) -> Result<PathBuf, Error> {
        let stem = video.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "captions".into());
        for n in 1.. {
            let name = if n == 1 { format!("{stem}.srt") } else { format!("{stem} ({n}).srt") };
            let path = video.with_file_name(name);
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    return match file.write_all(self.to_srt().as_bytes()) {
                        Ok(()) => Ok(path),
                        Err(e) => {
                            drop(file);
                            let _ = fs::remove_file(&path);
                            Err(e.into())
                        }
                    };
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
        unreachable!()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::Mutex;

    fn word(text: &str, start: f64, end: f64) -> Word {
        Word { text: text.into(), start, end }
    }

    fn speak(text: &str) -> Vec<Word> {
        text.split(' ').enumerate().map(|(i, w)| word(&format!(" {w}"), i as f64 * 0.3, i as f64 * 0.3 + 0.28)).collect()
    }

    #[test]
    fn captions_keep_to_two_readable_lines() {
        let text = "Die Geschwindigkeitsbegrenzung auf deutschen Autobahnen wird seit vielen Jahren diskutiert. Der Bundesverkehrsminister möchte daran aber nichts ändern, größere Städte schon.";
        let cues = build_cues(speak(text), "de", 60.0);
        assert!(cues.len() >= 2);
        for c in &cues {
            assert!(c.text.lines().count() <= 2 && c.text.lines().all(|l| l.chars().count() <= LINE), "{c:?}");
            assert!(c.end - c.start <= MAX_LENGTH + 0.01);
        }
        let joined = cues.iter().map(|c| c.text.replace('\n', " ")).collect::<Vec<_>>().join(" ");
        assert_eq!(joined, text);
        assert!(cues.windows(2).all(|w| w[0].end <= w[1].start));
    }

    #[test]
    fn a_word_longer_than_a_line_stays_whole() {
        let long = "Rindfleischetikettierungsüberwachungsaufgabenübertragungsgesetz";
        let cues = build_cues(speak(&format!("Das {long} gilt. {long}")), "de", 60.0);
        assert!(cues.iter().any(|c| c.text.lines().any(|l| l == long)), "{cues:?}");
    }

    #[test]
    fn word_parts_are_joined_and_pauses_split() {
        let cues = build_cues(vec![word(" Grö", 0.0, 0.2), word("ße", 0.2, 0.4), word(".", 0.4, 0.4), word(" Danach", 5.0, 5.4)], "de", 5.2);
        assert_eq!(cues.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["Größe.", "Danach"]);
        assert_eq!((cues[0].start, cues[0].end), (0.0, 1.0), "stays long enough to read");
        assert_eq!(cues[1].end, 5.2, "ends with the file");
        let cjk = build_cues((0..60).map(|i| word("語", i as f64 * 0.1, i as f64 * 0.1 + 0.1)).collect(), "ja", 60.0);
        assert!(cjk.iter().all(|c| c.text.lines().count() <= 2 && c.text.lines().all(|l| l.chars().count() <= LINE / 2)), "{cjk:?}");
    }

    #[test]
    fn long_silence_is_taken_out_and_times_are_put_back() {
        let tone = |s: usize| (0..s * RATE).map(|i| (i as f32 * 0.2).sin() * 0.3);
        let mut audio: Vec<f32> = vec![0.0; 5 * RATE];
        audio.extend(tone(3));
        audio.extend(vec![0.0; 10 * RATE]);
        audio.extend(tone(2));
        audio.extend(vec![0.0; RATE]);
        let (packed, joints) = shorten_silence(&audio);
        let seconds = packed.len() as f64 / RATE as f64;
        assert!((seconds - (KEEP + 3.0 + 2.0 * KEEP + 2.0 + 1.0)).abs() < 0.1, "{seconds}");
        assert!((original_time(&joints, KEEP) - 5.0).abs() < 0.05);
        assert!((original_time(&joints, KEEP + 2.9) - 7.9).abs() < 0.05);
        assert!((original_time(&joints, KEEP + 3.0 + 2.0 * KEEP) - 18.0).abs() < 0.05);
        assert!(shorten_silence(&vec![0.0; 60 * RATE]).0.is_empty());
        assert_eq!(shorten_silence(&tone(4).collect::<Vec<_>>()).0.len(), 4 * RATE);
    }

    #[test]
    fn long_audio_is_split_where_it_is_quiet() {
        let mut audio: Vec<f32> = (0..70 * RATE).map(|i| (i as f32 * 0.2).sin() * 0.3).collect();
        audio[24 * RATE..24 * RATE + RATE / 4].fill(0.0);
        let p = pieces(&audio, &[(44.0, 5.0)]);
        assert!((p[0].end as i64 - (24 * RATE + RATE / 8) as i64).abs() < RATE as i64 / 8, "{p:?}");
        assert_eq!(p[1].end, 44 * RATE);
        assert!(p.windows(2).all(|w| w[0].end == w[1].start) && p.iter().all(|r| r.len() <= 29 * RATE));
        assert_eq!(p.last().unwrap().end, audio.len());
        assert_eq!(pieces(&audio[..RATE], &[]), vec![0..RATE]);
    }

    #[test]
    fn made_up_text_is_dropped() {
        let said = |text: &str, no_speech, sure| Spoken { words: vec![word(text, 0.0, 1.0)], no_speech, sure };
        let kept = |list: Vec<Spoken>| drop_inventions(list).iter().map(Spoken::text).collect::<Vec<_>>();
        assert_eq!(kept(vec![said(" Ja.", 0.1, 0.9), said(" Hm hm", 0.9, 0.2), said(" ♪♪", 0.1, 0.9)]), ["ja."]);
        assert_eq!(kept(vec![said(" [Musik]", 0.0, 0.9), said(" (Applaus)", 0.0, 0.9), said(" [Musik] Guten Tag *lacht* zusammen", 0.0, 0.9)]).len(), 1);
        let split = Spoken { words: vec![word(" Ja", 0.0, 0.1), word(" [Mus", 0.1, 0.2), word("ik]", 0.2, 0.3), word(" gut", 0.3, 0.4)], no_speech: 0.0, sure: 0.9 };
        assert_eq!(kept(vec![split]), ["ja gut"]);
        assert_eq!(kept((0..9).map(|_| said(" Vielen Dank.", 0.1, 0.9)).collect()).len(), 2);
        assert!(kept(vec![said(" Untertitel im Auftrag des ZDF für funk, 2017", 0.1, 0.9), said(" Thanks for watching!", 0.5, 0.9), said(" SWR 2020", 0.0, 0.5)]).is_empty());
        assert_eq!(kept(vec![said(" Thanks for watching the kids.", 0.0, 0.9)]).len(), 1);
    }

    #[test]
    fn srt_is_utf8_and_never_replaces_a_file() {
        let c = Captions { language: "de".into(), cues: vec![Cue { start: 3661.5, end: 3663.0, text: "Größe, Übung,\nStraße".into() }] };
        assert_eq!(c.to_srt(), "1\n01:01:01,500 --> 01:01:03,000\nGröße, Übung,\nStraße\n\n");
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("Mein Film.mp4");
        fs::write(dir.path().join("Mein Film.srt"), "mine").unwrap();
        assert_eq!(c.save_next_to(&video).unwrap(), dir.path().join("Mein Film (2).srt"));
        assert_eq!(fs::read_to_string(dir.path().join("Mein Film.srt")).unwrap(), "mine");
    }

    #[test]
    fn knows_languages_and_models() {
        assert_eq!((track_language("de"), track_language("en"), track_language("xx")), ("deu", "eng", "xx"));
        let all = languages();
        assert!(all.len() > 90 && all.contains(&("de", "German".into())));
        assert!(MODELS.iter().all(|m| m.sha256.len() == 64 && !m.file.contains(".en")));
        assert!(model(DEFAULT_MODEL).is_some_and(|m| m.translates));
    }

    /// Serves `body`; `cut` ends the first answer early. Collects the Range headers.
    fn serve(body: Vec<u8>, cut: Option<usize>, ranges: bool) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for (n, stream) in listener.incoming().enumerate() {
                let mut stream = stream.unwrap();
                let range = BufReader::new(stream.try_clone().unwrap())
                    .lines()
                    .map_while(Result::ok)
                    .take_while(|l| !l.is_empty())
                    .filter_map(|l| l.to_lowercase().strip_prefix("range: bytes=").map(str::to_string))
                    .last();
                log.lock().unwrap().push(range.clone().unwrap_or_default());
                let from = range.filter(|_| ranges).and_then(|r| r.trim_end_matches('-').parse().ok()).unwrap_or(0);
                let status = if from > 0 { format!("206 Partial Content\r\nContent-Range: bytes {from}-{}/{}", body.len() - 1, body.len()) } else { "200 OK".into() };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len() - from);
                let end = cut.filter(|_| n == 0).unwrap_or(body.len());
                let _ = stream.write_all(&body[from..end]);
            }
        });
        (url, seen)
    }

    fn test_model(body: &[u8]) -> Model {
        let sum: String = Sha256::digest(body).iter().map(|b| format!("{b:02x}")).collect();
        Model { size: body.len() as u64, sha256: Box::leak(sum.into_boxed_str()), ..MODELS[0] }
    }

    #[test]
    fn an_interrupted_download_goes_on() {
        let body: Vec<u8> = (0..900_000u32).map(|i| (i % 251) as u8).collect();
        let m = test_model(&body);
        for ranges in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (url, seen) = serve(body.clone(), Some(500_000), ranges);
            let cancel = Cancel::default();
            assert!(download_from(&url, dir.path(), &m, &cancel, |_| {}).is_err());
            assert!(installed(dir.path(), &m).is_none());
            let mut last = 0;
            let path = download_from(&url, dir.path(), &m, &cancel, |n| last = n).unwrap();
            assert_eq!(fs::read(&path).unwrap(), body);
            assert_eq!(last, m.size);
            assert_eq!(seen.lock().unwrap()[1], "500000-");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
            download_from("http://127.0.0.1:1", dir.path(), &m, &cancel, |_| {}).expect("already there");
        }
    }

    #[test]
    fn a_wrong_or_cancelled_download_is_not_used() {
        let body = vec![7u8; 300_000];
        let m = Model { sha256: MODELS[0].sha256, ..test_model(&body) };
        let dir = tempfile::tempdir().unwrap();
        let (url, _) = serve(body, None, true);
        let cancel = Cancel::default();
        assert!(download_from(&url, dir.path(), &m, &cancel, |_| {}).unwrap_err().to_string().contains("damaged"));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(download_from(&url, dir.path(), &m, &cancel, |_| {}), Err(Error::Cancelled));
        assert!(installed(dir.path(), &m).is_none());
    }

    #[test]
    fn silence_needs_no_model() {
        let c = transcribe(Path::new("/nonexistent"), &vec![0.0; 20 * RATE], &Options::default(), &Cancel::default(), |_| {});
        if supported().is_ok() {
            assert!(c.unwrap().cues.is_empty());
        }
    }

    /// Real recognition. Needs a model (`WHISPER_MODEL`) and a folder with
    /// `de.f32` and `en.f32` (`WHISPER_AUDIO`): `cargo test -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a speech model and recordings"]
    fn recognises_speech() {
        let model = PathBuf::from(std::env::var("WHISPER_MODEL").unwrap());
        let audio = PathBuf::from(std::env::var("WHISPER_AUDIO").unwrap());
        let read = |name: &str| samples_from_f32le(&fs::read(audio.join(name)).unwrap());
        let run = |samples: &[f32], options: Options| {
            let began = std::time::Instant::now();
            let c = transcribe(&model, samples, &options, &Cancel::default(), |_| {}).unwrap();
            println!("--- {options:?}: {} in {:.1?} for {:.1} s\n{}", c.language, began.elapsed(), samples.len() as f64 / RATE as f64, c.to_srt());
            c
        };
        let all = |c: &Captions| c.cues.iter().map(|c| c.text.replace('\n', " ")).collect::<Vec<_>>().join(" ").to_lowercase();
        let german = read("de.f32");
        let auto = run(&german, Options::default());
        assert_eq!(auto.language, "de");
        assert!(all(&auto).contains("größe") && all(&auto).contains("straßen"), "umlauts and ß");
        let english = run(&read("en.f32"), Options::default());
        assert_eq!(english.language, "en");
        assert!(all(&english).contains("weather"));
        assert_eq!(run(&german, Options { translate: true, ..Default::default() }).language, "en");

        // German with an English quote in the middle and long silences.
        let mut mixed = german.clone();
        mixed.extend(vec![0.0; 40 * RATE]);
        mixed.extend(read("en.f32"));
        mixed.extend(vec![0.0; 20 * RATE]);
        let again = mixed.len() as f64 / RATE as f64;
        mixed.extend(&german);
        let c = run(&mixed, Options::default());
        assert_eq!(c.language, "de");
        assert!(c.cues.iter().any(|c| (c.start - again).abs() < 1.5), "times after a silence are right");

        // Noise and tones, no speech.
        let mut x = 1u32;
        let noise: Vec<f32> = (0..60 * RATE)
            .map(|i| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let chord = [220.0f32, 277.2, 329.6].iter().map(|f| (i as f32 / RATE as f32 * f * std::f32::consts::TAU).sin()).sum::<f32>();
                (x >> 16) as f32 / 65536.0 * 0.05 + chord * 0.1 * (1.0 + (i as f32 / 9000.0).sin())
            })
            .collect();
        let c = run(&noise, Options { language: Some("de".into()), translate: false });
        assert!(c.cues.is_empty(), "nothing is made up");

        let cancel = Cancel::default();
        let stop = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(3));
            stop.store(true, Ordering::Relaxed);
        });
        let began = std::time::Instant::now();
        assert_eq!(transcribe(&model, &mixed, &Options::default(), &cancel, |_| {}), Err(Error::Cancelled));
        assert!(began.elapsed() < Duration::from_secs(15));
    }
}
