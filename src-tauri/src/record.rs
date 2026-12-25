//! Recording from a microphone. The sound goes straight to a WAV file in
//! `<data dir>/audio-editor/recordings/`, so a crash loses at most the last second. The file is
//! deleted once the page has the audio and crash recovery holds a copy of it, or by a normal
//! quit. One that is found unclaimed at start was left by a crash and is offered again.
//!
//!   `<id>.wav`    32-bit float, one or two channels; its length counts, not its header
//!   `<id>.lock`   locked by the app the recording belongs to; freed by the system after a kill
//!
//! Nothing here opens a microphone except `Recorder::start`, and `stop` closes it.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample};
use ringbuf::traits::{Consumer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use serde::Serialize;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, UNIX_EPOCH};

type Res<T> = Result<T, String>;

const HEADER: u64 = 44;
/// The sizes in a WAV header are 32-bit.
const MAX_DATA: u64 = u32::MAX as u64 - 1024;
pub const MAX_GAIN_DB: f32 = 30.0;
const LEVEL_EVERY: Duration = Duration::from_millis(50);
const SAVE_EVERY: Duration = Duration::from_secs(1);
/// Samples per channel handed to the page at once, at most.
const MAX_READ: u64 = 1 << 20;

const NO_MICROPHONE: &str = "No microphone found. Connect one and try again.";
#[cfg(target_os = "macos")]
const NO_PERMISSION: &str = "The app may not use the microphone. Allow it in System Settings → Privacy & Security → Microphone.";
#[cfg(windows)]
const NO_PERMISSION: &str = "The app may not use the microphone. Allow it in Settings → Privacy & security → Microphone.";
#[cfg(not(any(target_os = "macos", windows)))]
const NO_PERMISSION: &str = "The app may not use the microphone. Check the sound settings of the system.";

#[derive(Debug, Clone, Serialize)]
pub struct Microphone {
    id: String,
    name: String,
}

/// What is connected. Does not open anything.
pub fn microphones() -> Vec<Microphone> {
    let mut found: Vec<Microphone> = Vec::new();
    for d in cpal::default_host().input_devices().into_iter().flatten() {
        let Ok(id) = d.id().map(|id| id.to_string()) else { continue };
        let name = name_of(&d).unwrap_or_else(|| id.clone());
        if !found.iter().any(|m| m.name == name) {
            found.push(Microphone { id, name });
        }
    }
    found
}

fn name_of(device: &cpal::Device) -> Option<String> {
    device.description().ok().map(|d| d.name().to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Format {
    pub rate: u32,
    pub channels: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Recording {
    pub id: String,
    #[serde(flatten)]
    pub format: Format,
    pub frames: u64,
    /// Unix time in milliseconds of the last write.
    pub saved_at: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Level {
    pub seconds: f64,
    /// Highest sample since the last report, per channel.
    pub peaks: [f32; 2],
    /// Not a single sample so far was other than zero.
    pub silent: bool,
}

#[derive(Debug, Serialize)]
pub struct Started {
    pub id: String,
    pub microphone: String,
    /// The chosen microphone is not connected, so this is the default one.
    pub fallback: bool,
}

#[derive(Debug, Serialize)]
pub struct Stopped {
    #[serde(flatten)]
    pub recording: Recording,
    pub silent: bool,
    /// Why it ended before the user stopped it.
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// The file
// ---------------------------------------------------------------------------

struct Writer {
    file: File,
    format: Format,
    data: u64,
}

impl Writer {
    fn create(path: &Path, format: Format) -> Res<Self> {
        let file = OpenOptions::new().write(true).create_new(true).open(path);
        let mut w = Writer { file: file.map_err(cannot_write)?, format, data: 0 };
        w.save()?;
        Ok(w)
    }

    fn write(&mut self, samples: &[f32]) -> Res<()> {
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        self.file.write_all(&bytes).map_err(cannot_write)?;
        self.data += bytes.len() as u64;
        Ok(())
    }

    fn room(&self) -> u64 {
        (MAX_DATA - self.data) / 4
    }

    /// Bring the header up to date and everything to the disk.
    fn save(&mut self) -> Res<()> {
        let Format { rate, channels } = self.format;
        let mut h = Vec::with_capacity(HEADER as usize);
        h.extend(b"RIFF");
        h.extend((36 + self.data as u32).to_le_bytes());
        h.extend(b"WAVEfmt ");
        h.extend(16u32.to_le_bytes());
        h.extend(3u16.to_le_bytes()); // IEEE float
        h.extend((channels as u16).to_le_bytes());
        h.extend(rate.to_le_bytes());
        h.extend((rate * channels * 4).to_le_bytes());
        h.extend((channels as u16 * 4).to_le_bytes());
        h.extend(32u16.to_le_bytes());
        h.extend(b"data");
        h.extend((self.data as u32).to_le_bytes());
        let mut write = || {
            self.file.seek(SeekFrom::Start(0))?;
            self.file.write_all(&h)?;
            self.file.seek(SeekFrom::End(0))?;
            self.file.sync_data()
        };
        write().map_err(cannot_write)
    }
}

fn cannot_write(e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::StorageFull {
        "The disk is full".into()
    } else {
        format!("Could not write the recording: {e}")
    }
}

fn inspect(path: &Path, id: &str) -> Option<Recording> {
    let mut h = [0u8; HEADER as usize];
    let mut file = File::open(path).ok()?;
    file.read_exact(&mut h).ok()?;
    let meta = file.metadata().ok()?;
    let u32_at = |at: usize| u32::from_le_bytes([h[at], h[at + 1], h[at + 2], h[at + 3]]);
    let format = Format { rate: u32_at(24), channels: u32::from(u16::from_le_bytes([h[22], h[23]])) };
    let ours = h.starts_with(b"RIFF") && &h[36..40] == b"data" && (1..=2).contains(&format.channels) && format.rate > 0;
    let saved = meta.modified().ok()?.duration_since(UNIX_EPOCH).unwrap_or_default();
    ours.then(|| Recording {
        id: id.into(),
        format,
        frames: (meta.len() - HEADER) / (4 * u64::from(format.channels)),
        saved_at: saved.as_millis() as u64,
    })
}

// ---------------------------------------------------------------------------
// From the microphone to the file
// ---------------------------------------------------------------------------

/// Shared by the sound card's callback, the writing thread and the page's commands.
struct Shared {
    stop: AtomicBool,
    gain: AtomicU32,
    /// Set by the sound system when the microphone is gone.
    failure: Mutex<Option<String>>,
}

impl Shared {
    fn new(gain_db: f32) -> Arc<Self> {
        let s = Shared { stop: AtomicBool::new(false), gain: AtomicU32::new(0), failure: Mutex::new(None) };
        s.set_gain(gain_db);
        Arc::new(s)
    }

    fn set_gain(&self, db: f32) {
        let db = if db.is_finite() { db.clamp(-MAX_GAIN_DB, MAX_GAIN_DB) } else { 0.0 };
        self.gain.store(10f32.powf(db / 20.0).to_bits(), Ordering::Relaxed);
    }

    fn failure(&self) -> Option<String> {
        self.failure.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// First one or two of `channels` interleaved channels. Broken samples become silence.
fn take_channels<T: SizedSample>(data: &[T], channels: usize, out: &mut Vec<f32>)
where
    f32: FromSample<T>,
{
    out.clear();
    for frame in data.chunks_exact(channels) {
        for &s in frame.iter().take(2) {
            let v = f32::from_sample_(s);
            out.push(if v.is_finite() { v } else { 0.0 });
        }
    }
}

struct Source {
    /// Keeps the microphone open.
    stream: Option<cpal::Stream>,
    samples: HeapCons<f32>,
    format: Format,
}

/// Write what comes in until told to stop. Returns whether all of it was silent, and what
/// went wrong, if anything. What was written up to then stays.
fn write_loop(mut source: Source, mut writer: Writer, shared: &Shared, on_level: impl Fn(Level)) -> (bool, Option<String>) {
    let channels = source.format.channels as usize;
    let mut buf = vec![0f32; 4096 * channels];
    let mut level = Level { silent: true, ..Level::default() };
    let (mut reported, mut saved) = (Instant::now(), Instant::now());
    let result = loop {
        // Read before the last samples are taken, so that none is left behind.
        let failure = shared.failure();
        let ending = failure.is_some() || shared.stop.load(Ordering::Acquire);
        if ending {
            source.stream = None; // the microphone is free from here on
        }
        let n = source.samples.pop_slice(&mut buf);
        let gain = f32::from_bits(shared.gain.load(Ordering::Relaxed));
        for (i, s) in buf[..n].iter_mut().enumerate() {
            level.silent &= *s == 0.0;
            *s *= gain;
            let peak = &mut level.peaks[i % channels];
            *peak = peak.max(s.abs());
        }
        if n as u64 > writer.room() {
            break Err("The longest possible recording is reached".to_string());
        }
        if let Err(e) = writer.write(&buf[..n]) {
            break Err(e);
        }
        if reported.elapsed() >= LEVEL_EVERY {
            reported = Instant::now();
            level.seconds = (writer.data / 4 / channels as u64) as f64 / f64::from(source.format.rate);
            if channels == 1 {
                level.peaks[1] = level.peaks[0];
            }
            on_level(level.clone());
            level.peaks = [0.0; 2];
        }
        if saved.elapsed() >= SAVE_EVERY {
            saved = Instant::now();
            if let Err(e) = writer.save() {
                break Err(e);
            }
        }
        if n == 0 {
            if ending {
                break failure.map_or(Ok(()), Err);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    drop(source);
    let kept = writer.save();
    (level.silent, result.and(kept).err())
}

fn plain(e: &cpal::Error) -> String {
    match e.kind() {
        ErrorKind::PermissionDenied => NO_PERMISSION.into(),
        ErrorKind::DeviceBusy => "Another app is using the microphone. Close it there and try again.".into(),
        ErrorKind::DeviceNotAvailable | ErrorKind::HostUnavailable => NO_MICROPHONE.into(),
        _ => format!("The microphone does not work: {e}"),
    }
}

/// Open the microphone. Has to stay on the thread it is called on.
fn open(wanted: Option<&str>, shared: &Arc<Shared>) -> Res<(Source, String, bool)> {
    let host = cpal::default_host();
    let chosen = wanted.and_then(|id| {
        host.input_devices().ok()?.find(|d| d.id().is_ok_and(|d| d.to_string() == id))
    });
    let fallback = wanted.is_some() && chosen.is_none();
    let device = chosen.or_else(|| host.default_input_device()).ok_or(NO_MICROPHONE)?;
    let config = device.default_input_config().map_err(|e| plain(&e))?;
    let format = Format { rate: config.sample_rate(), channels: u32::from(config.channels().clamp(1, 2)) };
    let (feed, samples) = HeapRb::<f32>::new((format.rate * format.channels * 10) as usize).split();
    let sample_format = config.sample_format();
    let build = match sample_format {
        SampleFormat::F32 => build::<f32>,
        SampleFormat::F64 => build::<f64>,
        SampleFormat::I8 => build::<i8>,
        SampleFormat::I16 => build::<i16>,
        SampleFormat::I24 => build::<cpal::I24>,
        SampleFormat::I32 => build::<i32>,
        SampleFormat::U8 => build::<u8>,
        SampleFormat::U16 => build::<u16>,
        SampleFormat::U32 => build::<u32>,
        other => return Err(format!("The microphone does not work: unknown format {other}")),
    };
    let stream = build(&device, &config.config(), feed, shared.clone()).map_err(|e| plain(&e))?;
    stream.play().map_err(|e| plain(&e))?;
    let name = name_of(&device).unwrap_or_default();
    Ok((Source { stream: Some(stream), samples, format }, name, fallback))
}

fn build<T: SizedSample + Send + 'static>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut feed: HeapProd<f32>,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, cpal::Error>
where
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels.max(1));
    let mut taken = Vec::with_capacity(16384);
    device.build_input_stream::<T, _, _>(
        *config,
        move |data: &[T], _| {
            take_channels(data, channels, &mut taken);
            // Never waits: samples are dropped if the disk stands still for ten seconds.
            feed.push_slice(&taken);
        },
        move |e| match e.kind() {
            // It goes on after these.
            ErrorKind::Xrun | ErrorKind::RealtimeDenied | ErrorKind::DeviceChanged => {}
            ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated => {
                let mut failure = shared.failure.lock().unwrap_or_else(|e| e.into_inner());
                failure.get_or_insert("The microphone was disconnected".into());
            }
            _ => eprintln!("microphone: {e}"),
        },
        None,
    )
}

// ---------------------------------------------------------------------------
// Recordings of this app and those left by a crash
// ---------------------------------------------------------------------------

struct Running {
    id: String,
    shared: Arc<Shared>,
    thread: JoinHandle<(bool, Option<String>)>,
}

#[derive(Default)]
struct State {
    running: Option<Running>,
    /// The microphone is being opened, which can take as long as the system asks the user.
    starting: bool,
    /// Locks of the recordings that belong to this app.
    own: HashMap<String, File>,
}

pub struct Recorder {
    dir: PathBuf,
    state: Mutex<State>,
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

impl Recorder {
    pub fn new(dir: PathBuf) -> Self {
        Recorder { dir, state: Mutex::default() }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wav(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.wav"))
    }

    fn lock_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.lock"))
    }

    /// `None` if another running app holds it.
    fn lock(&self, id: &str) -> Option<File> {
        let file = OpenOptions::new().write(true).create(true).truncate(false).open(self.lock_path(id)).ok()?;
        file.try_lock().ok()?;
        Some(file)
    }

    fn own(&self, id: &str) -> Res<Recording> {
        if !valid_id(id) || !self.state().own.contains_key(id) {
            return Err("Unknown recording".into());
        }
        inspect(&self.wav(id), id).ok_or_else(|| "The recording can't be read".into())
    }

    /// Open the microphone and record until `stop`. `on_level` is called about 20 times a second.
    pub fn start(
        &self,
        microphone: Option<String>,
        gain_db: f32,
        on_level: impl Fn(Level) + Send + 'static,
    ) -> Res<Started> {
        self.start_with(gain_db, on_level, move |shared| open(microphone.as_deref(), shared))
    }

    fn start_with(
        &self,
        gain_db: f32,
        on_level: impl Fn(Level) + Send + 'static,
        open: impl FnOnce(&Arc<Shared>) -> Res<(Source, String, bool)> + Send + 'static,
    ) -> Res<Started> {
        {
            let mut state = self.state();
            if state.running.is_some() || std::mem::replace(&mut state.starting, true) {
                return Err("Already recording".into());
            }
        }
        let started = self.begin(gain_db, on_level, open);
        self.state().starting = false;
        started
    }

    fn begin(
        &self,
        gain_db: f32,
        on_level: impl Fn(Level) + Send + 'static,
        open: impl FnOnce(&Arc<Shared>) -> Res<(Source, String, bool)> + Send + 'static,
    ) -> Res<Started> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        fs::create_dir_all(&self.dir).map_err(cannot_write)?;
        let lock = self.lock(&id).ok_or("Could not write the recording")?;
        let shared = Shared::new(gain_db);
        let (ready, opened) = mpsc::channel();
        let thread = {
            let (shared, path) = (shared.clone(), self.wav(&id));
            std::thread::spawn(move || {
                let source = open(&shared).and_then(|(source, name, fallback)| {
                    Ok((Writer::create(&path, source.format)?, source, name, fallback))
                });
                match source {
                    Ok((writer, source, name, fallback)) => {
                        let _ = ready.send(Ok((name, fallback)));
                        write_loop(source, writer, &shared, on_level)
                    }
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        (true, None)
                    }
                }
            })
        };
        // Without a time limit: the system may be asking the user for permission right now.
        match opened.recv().unwrap_or_else(|_| Err("The microphone does not work".into())) {
            Ok((microphone, fallback)) => {
                let mut state = self.state();
                state.own.insert(id.clone(), lock);
                state.running = Some(Running { id: id.clone(), shared, thread });
                Ok(Started { id, microphone, fallback })
            }
            Err(e) => {
                drop(lock);
                let _ = fs::remove_file(self.wav(&id));
                let _ = fs::remove_file(self.lock_path(&id));
                Err(e)
            }
        }
    }

    pub fn set_gain(&self, db: f32) {
        if let Some(r) = &self.state().running {
            r.shared.set_gain(db);
        }
    }

    /// Whether the recording ended by itself (microphone gone, disk full).
    pub fn ended(&self) -> bool {
        self.state().running.as_ref().is_some_and(|r| r.thread.is_finished())
    }

    /// Close the microphone and finish the file.
    pub fn stop(&self) -> Res<Stopped> {
        let running = self.state().running.take().ok_or("Not recording")?;
        running.shared.stop.store(true, Ordering::Release);
        let (silent, error) = running.thread.join().map_err(|_| "The recording stopped unexpectedly")?;
        Ok(Stopped { recording: self.own(&running.id)?, silent, error })
    }

    /// Interleaved samples as bytes.
    pub fn read(&self, id: &str, from: u64, frames: u64) -> Res<Vec<u8>> {
        let r = self.own(id)?;
        let frame = 4 * u64::from(r.format.channels);
        let from = from.min(r.frames);
        let mut out = vec![0; (frames.min(MAX_READ).min(r.frames - from) * frame) as usize];
        let read = File::open(self.wav(id)).and_then(|mut f| {
            f.seek(SeekFrom::Start(HEADER + from * frame))?;
            f.read_exact(&mut out)
        });
        read.map_err(|e| format!("The recording can't be read: {e}"))?;
        Ok(out)
    }

    /// Recordings of apps that are gone, newest first.
    pub fn left(&self) -> Vec<Recording> {
        let mut found = Vec::new();
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".wav").filter(|id| valid_id(id)) else { continue };
            if self.state().own.contains_key(id) || self.lock(id).is_none() {
                continue;
            }
            match inspect(&entry.path(), id) {
                Some(r) if r.frames > 0 => found.push(r),
                // Nothing was recorded yet when the app stopped.
                _ if entry.metadata().is_ok_and(|m| m.len() <= HEADER) => self.remove(id),
                _ => {}
            }
        }
        found.sort_by_key(|r| std::cmp::Reverse(r.saved_at));
        found
    }

    /// Take over a recording from `left`.
    pub fn claim(&self, id: &str) -> Res<Recording> {
        if !valid_id(id) || !self.wav(id).is_file() {
            return Err("Unknown recording".into());
        }
        let lock = self.lock(id).ok_or("Another window of the app is using this recording")?;
        self.state().own.insert(id.into(), lock);
        self.own(id)
    }

    fn remove(&self, id: &str) {
        let _ = fs::remove_file(self.wav(id));
        let _ = fs::remove_file(self.lock_path(id));
    }

    /// Delete a recording of this app, or one from `left`.
    pub fn discard(&self, id: &str) -> Res<()> {
        if !valid_id(id) || self.state().running.as_ref().is_some_and(|r| r.id == id) {
            return Err("Unknown recording".into());
        }
        let own = self.state().own.remove(id);
        if own.is_none() && self.lock(id).is_none() {
            return Err("Another window of the app is using this recording".into());
        }
        drop(own); // Windows can't delete an open file
        self.remove(id);
        Ok(())
    }

    /// Before the app exits. A recording that is still running is kept for the next start;
    /// the others are deleted if the user `quit`.
    pub fn close(&self, quit: bool) {
        let running = self.stop().ok().map(|s| s.recording.id);
        let own = std::mem::take(&mut self.state().own);
        for (id, lock) in own {
            drop(lock);
            if quit && Some(&id) != running.as_ref() {
                self.remove(&id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEREO: Format = Format { rate: 1000, channels: 2 };

    fn recorder(dir: &Path) -> Recorder {
        Recorder::new(dir.join("recordings"))
    }

    /// Start with a fake microphone; samples go into what is returned.
    fn start(r: &Recorder, gain_db: f32, format: Format, levels: mpsc::Sender<Level>) -> (Started, HeapProd<f32>) {
        let (feed, samples) = HeapRb::<f32>::new(10_000).split();
        let source = Source { stream: None, samples, format };
        let started = r.start_with(gain_db, move |l| drop(levels.send(l)), move |_| Ok((source, "Fake".into(), false)));
        (started.unwrap(), feed)
    }

    fn floats(bytes: &[u8]) -> Vec<f32> {
        bytes.chunks(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect()
    }

    #[test]
    fn records_to_a_wav_file_with_gain_and_level() {
        let tmp = tempfile::tempdir().unwrap();
        let r = recorder(tmp.path());
        let (tx, levels) = mpsc::channel();
        let (started, mut feed) = start(&r, 0.0, STEREO, tx.clone());
        assert!(r.start_with(0.0, |_| {}, |_| Err("never asked".into())).is_err(), "one at a time");
        feed.push_slice(&[0.5, -0.25, 0.1, 0.0]);
        let level = levels.recv().unwrap();
        assert_eq!((level.peaks, level.silent, level.seconds), ([0.5, 0.25], false, 0.002));
        r.set_gain(20.0);
        feed.push_slice(&[0.01, 0.02]);
        assert!(r.discard(&started.id).is_err(), "not while it runs");
        let stopped = r.stop().unwrap();
        assert_eq!((stopped.recording.frames, stopped.silent, stopped.error), (3, false, None));
        let samples = floats(&r.read(&started.id, 1, 99).unwrap());
        assert_eq!(samples[..2], [0.1, 0.0]);
        assert!((samples[2] - 0.1).abs() < 1e-6 && (samples[3] - 0.2).abs() < 1e-6);
        // The file is a plain WAV.
        let wav = crate::wav::read(&fs::read(r.wav(&started.id)).unwrap()).unwrap();
        assert_eq!((wav.rate, wav.channels.len(), wav.channels[1][0]), (1000, 2, -0.25));
        r.discard(&started.id).unwrap();
        assert_eq!(fs::read_dir(&r.dir).unwrap().count(), 0);
        assert!(r.read(&started.id, 0, 1).is_err());

        let (_, mut feed) = start(&r, 0.0, STEREO, tx);
        feed.push_slice(&[0.0; 10]);
        assert!(r.stop().unwrap().silent);
    }

    #[test]
    fn a_crash_keeps_the_recording_and_a_normal_quit_does_not() {
        let tmp = tempfile::tempdir().unwrap();
        let r = recorder(tmp.path());
        let (started, mut feed) = start(&r, 0.0, Format { rate: 8000, channels: 1 }, mpsc::channel().0);
        feed.push_slice(&[0.5; 4000]);
        let other = recorder(tmp.path());
        while fs::metadata(r.wav(&started.id)).unwrap().len() < HEADER + 16_000 {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(other.left(), [], "it belongs to a running app");
        assert!(other.claim(&started.id).is_err() && other.discard(&started.id).is_err());

        // What a crash leaves: the audio, a header that is behind, and no lock. A cut-off sample is dropped.
        let half = &fs::read(r.wav(&started.id)).unwrap()[..HEADER as usize + 10_003];
        r.stop().unwrap();
        r.close(true);
        assert_eq!(other.left(), [], "a normal quit deletes it");
        let id = "0123456789abcdef0123456789abcdef";
        fs::write(other.wav(id), half).unwrap();
        fs::write(other.wav(&id.replace('0', "1")), &half[..HEADER as usize]).unwrap();
        fs::write(other.dir.join("notes.wav"), half).unwrap();
        let left = other.left();
        assert_eq!((left.len(), left[0].frames, left[0].format.rate), (1, 2500, 8000));
        assert!(left[0].saved_at > 1_700_000_000_000);
        assert_eq!(fs::read_dir(&other.dir).unwrap().filter(|e| e.as_ref().unwrap().path().extension().unwrap() == "wav").count(), 2, "an empty one is swept");
        assert!(other.read(id, 0, 1).is_err(), "not taken over yet");
        other.claim(id).unwrap();
        assert_eq!(floats(&other.read(id, 2499, 10).unwrap()), [0.5]);
        assert_eq!(recorder(tmp.path()).left(), []);
        other.close(false);
        assert_eq!(recorder(tmp.path()).left().len(), 1, "the system shut down: kept");
    }

    #[test]
    fn closing_the_window_while_recording_keeps_it_for_the_next_start() {
        let tmp = tempfile::tempdir().unwrap();
        let r = recorder(tmp.path());
        let (started, mut feed) = start(&r, 0.0, STEREO, mpsc::channel().0);
        feed.push_slice(&[0.5; 100]);
        r.close(true);
        let left = recorder(tmp.path()).left();
        assert_eq!((left[0].id.as_str(), left[0].frames), (started.id.as_str(), 50));
    }

    #[test]
    fn a_lost_microphone_ends_the_recording_but_keeps_it() {
        let tmp = tempfile::tempdir().unwrap();
        let r = recorder(tmp.path());
        let (samples_in, shared_out) = mpsc::channel();
        let (mut feed, samples) = HeapRb::<f32>::new(1000).split();
        feed.push_slice(&[0.5; 10]);
        r.start_with(0.0, |_| {}, move |shared| {
            samples_in.send(shared.clone()).unwrap();
            Ok((Source { stream: None, samples, format: STEREO }, String::new(), true))
        })
        .unwrap();
        assert!(!r.ended());
        *shared_out.recv().unwrap().failure.lock().unwrap() = Some("gone".into());
        while !r.ended() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let stopped = r.stop().unwrap();
        assert_eq!((stopped.error.as_deref(), stopped.recording.frames), (Some("gone"), 5));
    }

    #[test]
    fn a_microphone_that_does_not_open_leaves_nothing_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let r = recorder(tmp.path());
        assert_eq!(r.start_with(0.0, |_| {}, |_| Err("no".into())).unwrap_err(), "no");
        assert_eq!(fs::read_dir(&r.dir).unwrap().count(), 0);
        assert!(r.stop().is_err());
        for id in ["", "../../x", "0123456789ABCDEF0123456789abcdef"] {
            assert!(r.read(id, 0, 1).is_err() && r.discard(id).is_err() && r.claim(id).is_err());
        }
    }

    #[test]
    fn keeps_two_channels_at_most() {
        let mut out = Vec::new();
        take_channels(&[1i16 << 14, 0, 9, i16::MIN, 0, 9], 3, &mut out);
        assert_eq!(out, [0.5, 0.0, -1.0, 0.0]);
        take_channels(&[0.5f32, f32::NAN], 1, &mut out);
        assert_eq!(out, [0.5, 0.0]);
    }
}
