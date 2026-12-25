//! "Separate Voice and Music": splits audio into two parts with Deezer's Spleeter (two
//! networks that see the loudness of 1024 frequencies over about 12 seconds), on this
//! computer. Only the networks are downloaded, once.
//!
//! The networks say how much of each frequency is voice at each moment. The voice is the
//! audio filtered by that, and the music is the audio minus the voice, so both together are
//! the original again. The work goes through files in blocks, however long the audio is.

use crate::captions::Cancel;
use crate::commands::{progress_emitter, raw_body, AppState, Scratch};
use crate::denoise::{hann, Complex, Fft};
use crate::engine::{self, Tools};
use crate::finish;
use crate::speech::Running;
use rten::{Model, ThreadPool};
use rten_tensor::prelude::*;
use rten_tensor::NdTensor;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tauri::ipc::Request;
use tauri::{AppHandle, State};

type Res<T> = Result<T, String>;

const URL: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/source-separation-models/sherpa-onnx-spleeter-2stems-fp16.tar.bz2";
const SIZE: u64 = 35_271_738;
const SHA256: &str = "d54561979bd2e08a51e7dbd99ac36bb47564e089eefd403636dbca93e811bba2";
/// Files in the archive and their sizes.
const VOICE: (&str, u64) = ("vocals.fp16.onnx", 19_681_017);
const MUSIC: (&str, u64) = ("accompaniment.fp16.onnx", 19_681_024);

/// What the networks were trained with.
const RATE: u32 = 44_100;
const WINDOW: usize = 4096;
const HOP: usize = 1024;
const BINS: usize = 1024;
/// Windows the networks see at once.
const FRAMES: usize = 512;
/// Of these, at either end, only as context: there the networks know less.
const CONTEXT: usize = 64;
const STEP: usize = FRAMES - 2 * CONTEXT;
/// Windows that overlap at any moment, minus one.
const LAP: usize = WINDOW / HOP - 1;
/// Above what the networks see (11 kHz), the voice is taken to be as strong as just below.
const TOP: usize = 256;

const CANCELLED: &str = "Cancelled";

// --------------------------------------------------------------- the networks

fn model_dir() -> Res<PathBuf> {
    Ok(dirs::cache_dir().ok_or("No folder for downloads was found")?.join("forge-suite").join("spleeter-2stems"))
}

fn installed(dir: &Path) -> bool {
    [VOICE, MUSIC].iter().all(|(name, size)| std::fs::metadata(dir.join(name)).is_ok_and(|m| m.is_file() && m.len() == *size))
}

struct Unfinished(PathBuf);
impl Drop for Unfinished {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn download(url: &str, dir: &Path, cancel: &Cancel, progress: impl Fn(f64)) -> Res<()> {
    let failed = |e: &dyn std::fmt::Display| format!("The model could not be downloaded: {e}");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .build()
        .into();
    let mut body = agent.get(url).call().map_err(|e| failed(&e))?.into_body().into_reader().take(SIZE + 1);
    let mut archive = Vec::with_capacity(SIZE as usize);
    let mut piece = vec![0; 1 << 18];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        match body.read(&mut piece).map_err(|e| failed(&e))? {
            0 => break,
            n => archive.extend_from_slice(&piece[..n]),
        }
        progress(archive.len() as f64 / SIZE as f64);
    }
    let sum: String = Sha256::digest(&archive).iter().map(|b| format!("{b:02x}")).collect();
    if sum != SHA256 {
        return Err("The downloaded model is damaged. Try again.".into());
    }
    unpack(&archive, dir)
}

/// Only the two networks, whatever else is in the archive.
fn unpack(archive: &[u8], dir: &Path) -> Res<()> {
    let failed = |e: std::io::Error| format!("The model could not be saved: {e}");
    std::fs::create_dir_all(dir).map_err(failed)?;
    let mut tar = tar::Archive::new(bzip2::read::BzDecoder::new(archive));
    for entry in tar.entries().map_err(failed)? {
        let mut entry = entry.map_err(failed)?;
        let path = entry.path().map_err(failed)?.into_owned();
        let Some((name, _)) = [VOICE, MUSIC].into_iter().find(|(name, _)| path.file_name().is_some_and(|f| f == *name)) else { continue };
        let part = Unfinished(dir.join(format!("{name}.{}.part", uuid::Uuid::new_v4().simple())));
        let mut out = File::create(&part.0).map_err(failed)?;
        std::io::copy(&mut entry, &mut out).and_then(|_| out.sync_all()).map_err(failed)?;
        drop(out);
        std::fs::rename(&part.0, dir.join(name)).map_err(failed)?;
    }
    if installed(dir) { Ok(()) } else { Err("The downloaded model is damaged. Try again.".into()) }
}

/// Loudness of two channels × `FRAMES` × `BINS` in; how much of it is voice, and music, out.
trait Network {
    fn run(&self, seen: &[f32], cancel: &Cancel) -> Res<(Vec<f32>, Vec<f32>)>;
}

struct Spleeter {
    voice: Model,
    music: Model,
    threads: Arc<ThreadPool>,
}

impl Spleeter {
    fn load(dir: &Path) -> Res<Spleeter> {
        let load = |(name, _): (&str, u64)| Model::load_file(dir.join(name)).map_err(|e| format!("The model could not be opened: {e}"));
        // One core stays free on larger machines, so that the computer stays usable.
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let threads = ThreadPool::with_num_threads(if cores > 2 { cores - 1 } else { cores });
        Ok(Spleeter { voice: load(VOICE)?, music: load(MUSIC)?, threads: Arc::new(threads) })
    }
}

impl Network for Spleeter {
    fn run(&self, seen: &[f32], cancel: &Cancel) -> Res<(Vec<f32>, Vec<f32>)> {
        let input = NdTensor::from_data([2, 1, FRAMES, BINS], seen.to_vec());
        let ask = |model: &Model| {
            if cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED.to_string());
            }
            let options = rten::RunOptions::default().with_thread_pool(Some(self.threads.clone()));
            let failed = |e: &dyn std::fmt::Display| format!("The separation failed: {e}");
            let out: NdTensor<f32, 4> =
                model.run_one(input.view().into(), Some(options)).map_err(|e| failed(&e))?.try_into().map_err(|e| failed(&e))?;
            if out.len() != seen.len() {
                return Err(failed(&"unexpected size"));
            }
            Ok(out.to_vec())
        };
        Ok((ask(&self.voice)?, ask(&self.music)?))
    }
}

// ------------------------------------------------------------------ the audio

/// Stereo samples of the raw file from position `from`, silence outside of it.
fn read_at(file: &mut File, from: i64, total: i64, out: &mut [Complex]) -> std::io::Result<()> {
    out.fill((0.0, 0.0));
    let (a, b) = (from.clamp(0, total), (from + out.len() as i64).clamp(0, total));
    if b <= a {
        return Ok(());
    }
    file.seek(SeekFrom::Start(a as u64 * 8))?;
    let mut bytes = vec![0; (b - a) as usize * 8];
    file.read_exact(&mut bytes)?;
    for (v, s) in out[(a - from) as usize..].iter_mut().zip(bytes.as_chunks::<8>().0) {
        *v = (f32::from_le_bytes([s[0], s[1], s[2], s[3]]), f32::from_le_bytes([s[4], s[5], s[6], s[7]]));
    }
    Ok(())
}

/// How much of each frequency of a channel's window is voice, for bins 0 to `WINDOW / 2`.
fn share(voice: &[f32], music: &[f32], out: &mut [f32]) {
    for ((o, v), m) in out.iter_mut().zip(voice).zip(music) {
        let (v, m) = (v * v, m * m);
        *o = (v + 5e-11) / (v + m + 1e-10);
    }
    let above = out[BINS - TOP..BINS].iter().sum::<f32>() / TOP as f32;
    out[BINS..].fill(above);
}

/// Write the voice in `src` to `dst`, both raw stereo at `RATE`. The memory it takes does not
/// depend on the length.
fn extract_voice(src: &Path, dst: &Path, network: &impl Network, cancel: &Cancel, progress: impl Fn(f64)) -> Res<()> {
    let io = |e: std::io::Error| e.to_string();
    let mut file = File::open(src).map_err(io)?;
    let total = (file.metadata().map_err(io)?.len() / 8) as i64;
    let mut out = BufWriter::new(File::create(dst).map_err(io)?);
    let fft = Fft::new(WINDOW);
    let window = hann(WINDOW);
    let gain = 1.0 / (1.5 * WINDOW as f32); // the squared windows add up to 1.5

    // Window `t` begins at sample (t - LAP) * HOP, so every sample is in LAP + 1 of them.
    let windows = (total as usize).div_ceil(HOP) + LAP;
    let mut samples = vec![(0.0, 0.0); (FRAMES + LAP) * HOP];
    let mut spectra = vec![(0.0, 0.0); FRAMES * WINDOW];
    let mut seen = vec![0.0; 2 * FRAMES * BINS];
    let mut mask = [vec![0.0; WINDOW / 2 + 1], vec![0.0; WINDOW / 2 + 1]];
    let mut made = vec![(0.0f32, 0.0f32); (STEP + LAP) * HOP];
    let mut at = -((LAP * HOP) as i64); // position of the first sample in `made`
    for first in (0..windows).step_by(STEP) {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        progress(first as f64 / windows as f64);
        let begin = (first as i64 - CONTEXT as i64 - LAP as i64) * HOP as i64;
        read_at(&mut file, begin, total, &mut samples).map_err(io)?;
        for (f, z) in spectra.as_chunks_mut::<WINDOW>().0.iter_mut().enumerate() {
            for ((z, s), w) in z.iter_mut().zip(&samples[f * HOP..]).zip(&window) {
                *z = (s.0 * w, s.1 * w);
            }
            fft.forward(z);
            // Both channels in one transform: taken apart by symmetry.
            for k in 0..BINS {
                let (a, b) = (z[k], z[(WINDOW - k) % WINDOW]);
                seen[f * BINS + k] = 0.5 * (a.0 + b.0).hypot(a.1 - b.1);
                seen[(FRAMES + f) * BINS + k] = 0.5 * (a.1 + b.1).hypot(b.0 - a.0);
            }
        }
        let (voice, music) = network.run(&seen, cancel)?;
        for f in 0..STEP.min(windows - first) {
            let row = CONTEXT + f;
            for (c, mask) in mask.iter_mut().enumerate() {
                let part = (c * FRAMES + row) * BINS..(c * FRAMES + row + 1) * BINS;
                share(&voice[part.clone()], &music[part], mask);
            }
            let z = &mut spectra[row * WINDOW..(row + 1) * WINDOW];
            for k in 0..=WINDOW / 2 {
                let j = (WINDOW - k) % WINDOW;
                let (a, b) = (z[k], z[j]);
                let (l, r) = (mask[0][k], mask[1][k]);
                let left = (0.5 * (a.0 + b.0) * l, 0.5 * (a.1 - b.1) * l);
                let right = (0.5 * (a.1 + b.1) * r, 0.5 * (b.0 - a.0) * r);
                z[k] = (left.0 - right.1, left.1 + right.0);
                z[j] = (left.0 + right.1, right.0 - left.1);
            }
            fft.inverse(z);
            for ((o, z), w) in made[f * HOP..].iter_mut().zip(z.iter()).zip(&window) {
                o.0 += z.0 * w * gain;
                o.1 += z.1 * w * gain;
            }
        }
        // What no later window adds to is done.
        for (i, s) in made[..STEP * HOP].iter().enumerate() {
            if (0..total).contains(&(at + i as i64)) {
                out.write_all(&s.0.to_le_bytes()).and_then(|()| out.write_all(&s.1.to_le_bytes())).map_err(io)?;
            }
        }
        at += (STEP * HOP) as i64;
        made.copy_within(STEP * HOP.., 0);
        made[LAP * HOP..].fill((0.0, 0.0));
    }
    out.flush().map_err(io)?;
    progress(1.0);
    Ok(())
}

/// Two WAVs with the rate, channels (at most two) and length of `src`, that add up to it.
async fn separate<N: Network + Send + 'static>(
    tools: &Tools,
    dir: &Path,
    (src, voice, music): (&Path, &Path, &Path),
    network: impl FnOnce() -> Res<N> + Send + 'static,
    cancel: Cancel,
    progress: impl Fn(f64) + Send + 'static,
) -> Res<()> {
    let info = engine::probe(tools, src).await?;
    let channels = info.channels.clamp(1, 2);
    let (raw, filtered) = (dir.join("in.raw"), dir.join("voice.raw"));
    let run = async |args: &[&str]| {
        let mut all = engine::base_args();
        all.extend(args.iter().map(|a| a.to_string()));
        engine::run(&tools.ffmpeg, &all, &[src, &raw, voice]).await.map(drop)
    };
    let path = engine::path_arg;
    let as_stereo = if channels == 1 { "pan=stereo|c0=c0|c1=c0" } else { "aformat=channel_layouts=stereo" };
    let rate = RATE.to_string();
    run(&["-i", &path(src), "-af", as_stereo, "-ar", &rate, "-f", "f32le", &path(&raw)]).await?;
    {
        let (raw, filtered) = (raw.clone(), filtered.clone());
        tauri::async_runtime::spawn_blocking(move || extract_voice(&raw, &filtered, &network()?, &cancel, progress))
            .await
            .map_err(|e| e.to_string())??;
    }
    let (from_stereo, layout, negative) = match channels {
        1 => ("pan=mono|c0=0.5*c0+0.5*c1", "mono", "pan=mono|c0=-1*c0"),
        _ => ("anull", "stereo", "pan=stereo|c0=-1*c0|c1=-1*c1"),
    };
    // Changing the rate can add or lose a sample at the end: the original sets the length.
    let mix = "amix=inputs=2:duration=first:normalize=0";
    let graph = format!(
        "[0:a]aformat=channel_layouts={layout},asplit[s1][s2];[1:a]{from_stereo},aresample={},apad,asplit[v1][v2];\
         [s1]volume=0[none];[none][v1]{mix}[voice];[v2]{negative}[minus];[s2][minus]{mix}[music]",
        info.sample_rate
    );
    let output = ["-c:a", "pcm_f32le", "-f", "wav"];
    let (src, filtered, voice, music) = (path(src), path(&filtered), path(voice), path(music));
    let mut args = vec!["-i", &src, "-f", "f32le", "-ar", &rate, "-ac", "2", "-i", &filtered, "-filter_complex", &graph];
    args.extend(["-map", "[voice]"].iter().chain(&output));
    args.push(&voice);
    args.extend(["-map", "[music]"].iter().chain(&output));
    args.push(&music);
    run(&args).await
}

// ------------------------------------------------------------------- commands

#[derive(Serialize)]
pub struct SeparateInfo {
    installed: bool,
    /// Download size in bytes.
    size: u64,
}

#[tauri::command]
pub async fn separate_info() -> Res<SeparateInfo> {
    Ok(SeparateInfo { installed: installed(&model_dir()?), size: SIZE })
}

/// The page has asked the user before.
#[tauri::command]
pub async fn separate_download(app: AppHandle, running: State<'_, Running>) -> Res<()> {
    let dir = model_dir()?;
    let job = running.start()?;
    let cancel = job.cancel.clone();
    let progress = progress_emitter(&app, "download");
    tauri::async_runtime::spawn_blocking(move || download(URL, &dir, &cancel, progress)).await.map_err(|e| e.to_string())?
}

#[derive(Serialize)]
pub struct Separated {
    /// Stored WAVs, for `get_audio` and `discard_audio`.
    voice: String,
    music: String,
}

/// Body: 32-bit float WAV.
#[tauri::command]
pub async fn separate_voice(app: AppHandle, state: State<'_, AppState>, running: State<'_, Running>, request: Request<'_>) -> Res<Separated> {
    finish::stop(&app);
    let wav = raw_body(&request)?;
    let models = model_dir()?;
    if !installed(&models) {
        return Err("The model is no longer there".into());
    }
    let job = running.start()?;
    let tools = state.tools()?.clone();
    let scratch = Scratch(state.job_dir("separate")?);
    let src = scratch.0.join("in.wav");
    tokio::fs::write(&src, &wav).await.map_err(|e| e.to_string())?;
    drop(wav);
    let keep = || -> Res<(String, Scratch)> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let folder = state.session.join(&id);
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        Ok((id, Scratch(folder)))
    };
    let (voice, music) = (keep()?, keep()?);
    let progress = progress_emitter(&app, "separate");
    let files = (src.as_path(), &*voice.1.0.join("audio.wav"), &*music.1.0.join("audio.wav"));
    separate(&tools, &scratch.0, files, move || Spleeter::load(&models), job.cancel.clone(), progress).await?;
    let ((voice, a), (music, b)) = (voice, music);
    std::mem::forget((a, b)); // until `discard_audio`
    Ok(Separated { voice, music })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wav;

    /// Says that a fixed part of everything is voice.
    struct Fixed(f32);
    impl Network for Fixed {
        fn run(&self, seen: &[f32], _: &Cancel) -> Res<(Vec<f32>, Vec<f32>)> {
            Ok((seen.iter().map(|s| (s + 1e-3) * self.0).collect(), seen.iter().map(|s| (s + 1e-3) * (1.0 - self.0)).collect()))
        }
    }

    fn noise(seed: u32, n: usize) -> Vec<f32> {
        let mut x = seed;
        let next = move |_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 8) as f32 / (1 << 24) as f32 - 0.5
        };
        (0..n).map(next).collect()
    }

    fn peak_difference<'a>(a: &[f32], b: impl IntoIterator<Item = &'a f32>) -> f32 {
        a.iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
    }

    #[test]
    fn everything_or_nothing_is_voice_without_seams() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("a"), dir.path().join("b"));
        // Shorter than a window, and longer than two blocks.
        for n in [1, 700, WINDOW, 2 * STEP * HOP + 12_345] {
            let (l, r) = (noise(1, n), noise(2, n));
            let raw: Vec<f32> = l.iter().zip(&r).flat_map(|(l, r)| [*l, *r]).collect();
            std::fs::write(&src, raw.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<_>>()).unwrap();
            for (part, expected) in [(1.0, 1.0), (0.0, 0.0), (0.5, 0.5)] {
                extract_voice(&src, &dst, &Fixed(part), &Cancel::default(), |_| {}).unwrap();
                let out = crate::captions::samples_from_f32le(&std::fs::read(&dst).unwrap());
                assert_eq!(out.len(), raw.len());
                let wanted: Vec<f32> = raw.iter().map(|s| s * expected).collect();
                assert!(peak_difference(&out, &wanted) < 1e-4, "{n} {part}: {}", peak_difference(&out, &wanted));
            }
        }
        let cancel = Cancel::default();
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(extract_voice(&src, &dst, &Fixed(1.0), &cancel, |_| {}).unwrap_err(), CANCELLED);
    }

    #[tokio::test]
    async fn both_parts_have_the_form_of_the_original_and_add_up_to_it() {
        let tools = Tools::resolve().expect("ffmpeg available for tests");
        for (rate, channels) in [(48_000, 2), (44_100, 1), (22_050, 2), (96_000, 1), (48_000, 6)] {
            let dir = tempfile::tempdir().unwrap();
            let [src, voice, music] = ["s.wav", "v.wav", "m.wav"].map(|n| dir.path().join(n));
            let audio: Vec<Vec<f32>> = (0..channels).map(|c| noise(c + 1, rate as usize * 3 / 2 + 7).iter().map(|s| s * 0.3).collect()).collect();
            std::fs::write(&src, wav::write(&audio, rate)).unwrap();
            separate(&tools, dir.path(), (&src, &voice, &music), || Ok(Fixed(0.7)), Cancel::default(), |_| {}).await.unwrap();
            let [voice, music] = [voice, music].map(|p| wav::read(&std::fs::read(p).unwrap()).unwrap());
            for part in [&voice, &music] {
                assert_eq!((part.rate, part.channels.len(), part.channels[0].len()), (rate, channels.min(2) as usize, audio[0].len()));
            }
            assert!(voice.channels[0].iter().any(|s| s.abs() > 0.05));
            if channels <= 2 {
                for (c, original) in audio.iter().enumerate() {
                    let sum: Vec<f32> = voice.channels[c].iter().zip(&music.channels[c]).map(|(a, b)| a + b).collect();
                    assert!(peak_difference(original, &sum) < 1e-5, "{rate} {channels}");
                }
            }
        }
    }

    #[test]
    fn a_damaged_download_is_refused() {
        use std::io::{BufRead, BufReader};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", server.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in server.incoming().flatten() {
                let mut lines = BufReader::new(&stream).lines();
                while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
                let _ = (&stream).write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope");
            }
        });
        let dir = tempfile::tempdir().unwrap();
        assert!(download(&url, dir.path(), &Cancel::default(), |_| {}).unwrap_err().contains("damaged"));
        let stop = Cancel::default();
        stop.store(true, Ordering::Relaxed);
        assert_eq!(download(&url, dir.path(), &stop, |_| {}).unwrap_err(), CANCELLED);
        assert!(!installed(dir.path()) && std::fs::read_dir(dir.path()).unwrap().next().is_none());
    }

    /// With the real networks: downloads them into `SEPARATE_MODELS` if they are not there, and
    /// separates `SEPARATE_VOICE` (speech) from `SEPARATE_MUSIC`, both WAV of the same length:
    /// `cargo test --release -- --ignored --nocapture separates`.
    #[tokio::test]
    #[ignore = "downloads 35 MB and needs recordings"]
    async fn separates_speech_from_music() {
        let tools = Tools::resolve().expect("ffmpeg available for tests");
        let [models, speech, tune] = ["MODELS", "VOICE", "MUSIC"].map(|n| PathBuf::from(std::env::var(format!("SEPARATE_{n}")).unwrap()));
        if !installed(&models) {
            let dir = models.clone();
            tokio::task::spawn_blocking(move || download(&std::env::var("SEPARATE_URL").unwrap_or(URL.into()), &dir, &Cancel::default(), |_| {})).await.unwrap().unwrap();
        }
        let [speech, tune] = [speech, tune].map(|p| wav::read(&std::fs::read(p).unwrap()).unwrap());
        let mixed: Vec<Vec<f32>> = speech.channels.iter().zip(&tune.channels).map(|(a, b)| a.iter().zip(b).map(|(a, b)| a + b).collect()).collect();
        let dir = tempfile::tempdir().unwrap();
        let [src, voice, music] = ["s.wav", "v.wav", "m.wav"].map(|n| dir.path().join(n));
        std::fs::write(&src, wav::write(&mixed, speech.rate)).unwrap();
        let began = std::time::Instant::now();
        separate(&tools, dir.path(), (&src, &voice, &music), move || Spleeter::load(&models), Cancel::default(), |_| {}).await.unwrap();
        println!("{:.1?} for {:.1} s", began.elapsed(), mixed[0].len() as f64 / f64::from(speech.rate));
        let [voice, music] = [voice, music].map(|p| wav::read(&std::fs::read(p).unwrap()).unwrap());
        // How much of a source is in a result, in dB.
        let part = |of: &[f32], within: &[f32]| {
            let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| f64::from(a * b)).sum::<f64>();
            20.0 * (dot(of, within) / dot(of, of)).abs().log10()
        };
        for c in 0..mixed.len() {
            let left = (part(&speech.channels[c], &music.channels[c]), part(&tune.channels[c], &voice.channels[c]));
            let kept = (part(&speech.channels[c], &voice.channels[c]), part(&tune.channels[c], &music.channels[c]));
            println!("voice left in music {:.1} dB, music left in voice {:.1} dB; kept {:.1} and {:.1} dB", left.0, left.1, kept.0, kept.1);
            assert!(left.0 < -15.0 && left.1 < -12.0 && kept.0 > -2.0 && kept.1 > -2.0);
        }
    }
}
