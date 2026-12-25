//! Batch convert: find the audio files of a folder and write a converted copy of each one
//! into another (or the same) folder. Sources are only read, and no existing file is ever
//! replaced: a taken name gets a number, and results appear under their name only when complete.

use crate::commands::{reserve_file, Scratch, MAX_BYTES};
use crate::engine::{self, EncodeOptions, Res, Tags, Tools};
use crate::loudness;
use serde::Serialize;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

pub const EXTENSIONS: &[&str] = &[
    "wav", "mp3", "flac", "m4a", "m4b", "ogg", "oga", "opus", "mp4", "aac", "aif", "aiff", "aifc", "webm", "wma", "mka",
    "mkv", "mov", "caf", "w64", "amr", "ac3", "ape", "wv", "mp2", "au",
];
pub const MAX_FILES: usize = 10_000;
const CEILING_DB: f64 = -1.0;

#[derive(Debug, Default)]
pub struct Scan {
    /// Relative to the scanned folder, in reading order.
    pub files: Vec<PathBuf>,
    /// Files that are not audio, going by their name.
    pub other: usize,
    /// Links that lead nowhere and folders that can't be read.
    pub unreadable: usize,
    pub truncated: bool,
}

/// List the audio files in `root`. Links to folders are never followed, so loops can't occur.
/// Hidden entries and `exclude` (the output folder) are left out.
pub fn scan(root: &Path, subfolders: bool, exclude: Option<&Path>) -> Res<Scan> {
    std::fs::read_dir(root).map_err(|e| format!("could not read {}: {e}", root.display()))?;
    let exclude = exclude.and_then(|p| p.canonicalize().ok()).filter(|p| root.canonicalize().is_ok_and(|r| r != *p));
    let mut scan = Scan::default();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(root.join(&folder)) else {
            scan.unreadable += 1;
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let rel = folder.join(&name);
            if name.as_encoded_bytes().starts_with(b".") {
                continue;
            }
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if subfolders && !exclude.as_ref().is_some_and(|x| entry.path().canonicalize().is_ok_and(|p| p == *x)) {
                    folders.push(rel);
                }
                continue;
            }
            let audio = rel.extension().is_some_and(|e| EXTENSIONS.contains(&&*e.to_string_lossy().to_lowercase()));
            // Follows a link; pipes and devices are not files.
            match std::fs::metadata(entry.path()) {
                Ok(m) if m.is_file() && audio => scan.files.push(rel),
                Ok(m) if m.is_dir() => {} // a link to a folder
                Ok(_) => scan.other += 1,
                Err(_) => scan.unreadable += 1,
            }
        }
    }
    let lower = |p: &Path| p.to_string_lossy().to_lowercase();
    scan.files.sort_by_cached_key(|p| (p.parent().map(lower), lower(p), p.clone()));
    scan.truncated = scan.files.len() > MAX_FILES;
    scan.files.truncate(MAX_FILES);
    Ok(scan)
}

/// A name as it was, minus what some file systems refuse and with room for " (2).flac".
fn clean(name: &OsStr) -> String {
    let name = name.to_string_lossy();
    let mut out: String =
        name.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    while out.len() > 230 {
        out.pop();
    }
    let out = out.trim_end_matches([' ', '.']);
    if out.is_empty() { "audio".into() } else { out.into() }
}

/// The folder in `root` that mirrors the source's subfolder. Refuses links, which could lead outside.
fn target_folder(root: &Path, rel: &Path) -> Res<PathBuf> {
    let mut folder = root.to_path_buf();
    for part in rel.parent().into_iter().flat_map(Path::components) {
        let Component::Normal(name) = part else { return Err("invalid subfolder".into()) };
        folder.push(clean(name));
        match std::fs::symlink_metadata(&folder) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Err(format!("{} is not a plain folder", folder.display())),
            Err(_) => std::fs::create_dir(&folder).map_err(|e| format!("could not create {}: {e}", folder.display()))?,
        }
    }
    Ok(folder)
}

/// Held while a result is copied to its place.
static PLACING: Mutex<()> = Mutex::new(());

/// Before the app exits: let a running copy finish and allow no new one, so none is cut off.
pub fn finish() {
    std::mem::forget(PLACING.lock());
}

struct Unfinished(PathBuf);
impl Drop for Unfinished {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Copy a finished encode into `root` under the source's name.
fn place(encoded: &Path, root: &Path, rel: &Path, ext: &str) -> Res<PathBuf> {
    if !root.is_dir() {
        return Err("The output folder is no longer there".into());
    }
    let folder = target_folder(root, rel)?;
    let part = Unfinished(folder.join(format!(".{}.part", uuid::Uuid::new_v4().simple())));
    std::fs::copy(encoded, &part.0).map_err(|e| format!("could not save to {}: {e}", folder.display()))?;
    let dest = reserve_file(&folder, &clean(rel.file_stem().unwrap_or_default()), ext)?;
    std::fs::rename(&part.0, &dest).map_err(|e| {
        let _ = std::fs::remove_file(&dest); // only the placeholder made above
        format!("could not save {}: {e}", dest.display())
    })?;
    Ok(dest)
}

#[derive(Debug, Serialize)]
pub struct Converted {
    /// Relative to the output folder.
    pub file_name: String,
    /// Loudness of the result, when a target was given and could be measured.
    pub loudness: Option<f64>,
    /// The audio was too short or too quiet for the target; it was converted unchanged.
    pub unmeasurable: bool,
}

pub struct Job<'a> {
    pub input: &'a Path,
    pub rel: &'a Path,
    pub output: &'a Path,
    /// Its tags replace those of the source.
    pub options: &'a EncodeOptions,
    pub target_lufs: Option<f64>,
}

/// Convert one file. `cancelled` stops everything up to the final copy, which always completes.
pub async fn convert(
    tools: &Tools,
    job: Job<'_>,
    scratch: Scratch,
    progress: &(dyn Fn(&'static str, f64) + Send + Sync),
    cancelled: impl std::future::Future<Output = ()>,
) -> Res<Converted> {
    let ext = engine::export_format(&job.options.format).ok_or(engine::NO_FORMAT)?.ext;
    let dir = &scratch.0;
    let encoded = dir.join(format!("out.{ext}"));
    let work = async {
        let mut source = job.input.join(job.rel);
        if source.to_str().is_none() {
            // The name can't be passed on as text.
            let copy = dir.join("source");
            tokio::fs::copy(&source, &copy).await.map_err(|e| e.to_string())?;
            source = copy;
        }
        let info = engine::probe(tools, &source).await?;
        let too_long = || "Too long: decoded, it is larger than 4 GB".to_string();
        let bytes = info.duration.unwrap_or(0.0) * f64::from(info.sample_rate) * f64::from(info.channels) * 4.0;
        if bytes > MAX_BYTES as f64 {
            return Err(too_long());
        }
        let mut wav = dir.join("audio.wav");
        engine::decode_to_wav(tools, &source, &wav, info.duration, Some(&|p| progress("decode", p))).await?;
        if tokio::fs::metadata(&wav).await.map_err(|e| e.to_string())?.len() > MAX_BYTES as u64 {
            return Err(too_long());
        }
        let mut result = (None, false);
        if let Some(target) = job.target_lufs {
            if engine::stereo_at_most(ext) && info.channels > 2 {
                // Mixing down changes the loudness, so it comes first.
                let stereo = dir.join("stereo.wav");
                engine::downmix(tools, &wav, &stereo).await?;
                wav = stereo;
            }
            let louder = dir.join("loudness.wav");
            let report = |p| progress("loudness", p);
            match loudness::normalize(tools, &wav, &louder, target, CEILING_DB, Some(&report)).await {
                Ok(r) => {
                    result.0 = r.after.integrated;
                    wav = louder;
                }
                Err(e) if e == loudness::UNMEASURABLE => result.1 = true,
                Err(e) => return Err(e),
            }
        }
        let (own, kept) = (&job.options.tags, info.tags);
        let tags = Tags { title: own.title.clone().or(kept.title), artist: own.artist.clone().or(kept.artist) };
        let options = EncodeOptions { tags, ..job.options.clone() };
        engine::encode(tools, &wav, &encoded, &options, Some(&|p| progress("encode", p))).await?;
        Ok(result)
    };
    let (loudness, unmeasurable) = tokio::select! {
        biased;
        () = cancelled => return Err("Cancelled".into()),
        done = work => done?,
    };
    let (output, rel) = (job.output.to_path_buf(), job.rel.to_path_buf());
    let dest = tokio::task::spawn_blocking(move || {
        let _placing = PLACING.lock();
        let dest = place(&encoded, &output, &rel, ext)?;
        drop(scratch);
        Ok::<_, String>(dest.strip_prefix(&output).unwrap_or(&dest).display().to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(Converted { file_name: dest, loudness, unmeasurable })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::fs;

    fn folder() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ae-batch-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Every file below `dir` with its content.
    fn contents(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        let mut todo = vec![dir.to_path_buf()];
        while let Some(d) = todo.pop() {
            for e in fs::read_dir(d).unwrap().flatten() {
                match e.file_type().unwrap() {
                    t if t.is_dir() => todo.push(e.path()),
                    t if t.is_file() => {
                        let name = e.path().strip_prefix(dir).unwrap().to_string_lossy().into_owned();
                        out.insert(name, fs::read(e.path()).unwrap());
                    }
                    _ => {}
                }
            }
        }
        out
    }

    async fn run(tools: &Tools, input: &Path, output: &Path, rel: &str, format: &str, target: Option<f64>) -> Res<Converted> {
        let options = EncodeOptions::of(format);
        let job = Job { input, rel: Path::new(rel), output, options: &options, target_lufs: target };
        convert(tools, job, Scratch(folder()), &|_, _| {}, std::future::pending()).await
    }

    #[test]
    fn scanning() {
        let root = folder();
        for f in ["b.WAV", "a.flac", "notes.txt", ".hidden.wav", "._b.wav", "sub/c.mp3", "sub/deep/ü 音.ogg", "out/a.mp3"] {
            fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            fs::write(root.join(f), b"x").unwrap();
        }
        #[cfg(unix)]
        for (to, link) in [("..", "sub/up"), ("loop.wav", "loop.wav"), ("gone", "gone.wav"), ("a.flac", "link.flac"), (".", "me.wav")] {
            std::os::unix::fs::symlink(to, root.join(link)).unwrap();
        }
        let names = |s: &Scan| s.files.iter().map(|p| p.to_string_lossy().replace('\\', "/")).collect::<Vec<_>>();
        let flat = scan(&root, false, None).unwrap();
        let deep = scan(&root, true, Some(&root.join("out"))).unwrap();
        #[cfg(unix)]
        {
            assert_eq!(names(&flat), ["a.flac", "b.WAV", "link.flac"]);
            assert_eq!(names(&deep), ["a.flac", "b.WAV", "link.flac", "sub/c.mp3", "sub/deep/ü 音.ogg"]);
            assert_eq!((deep.other, deep.unreadable), (1, 2));
        }
        #[cfg(not(unix))]
        assert_eq!((names(&flat).len(), names(&deep).len()), (2, 4));
        assert!(names(&scan(&root, true, Some(&root)).unwrap()).contains(&"out/a.mp3".to_string()));
        assert!(scan(&root.join("missing"), true, None).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn names() {
        assert_eq!(clean(OsStr::new("Cafe\u{301} 🎧 – नमस्ते")), "Cafe\u{301} 🎧 – नमस्ते");
        assert_eq!(clean(OsStr::new("a:b?\n.")), "a_b__");
        assert_eq!(clean(OsStr::new("...")), "audio");
        assert!(clean(OsStr::new(&"é".repeat(127))).len() <= 230);
    }

    #[tokio::test]
    async fn converts_without_touching_anything_else() {
        let tools = Tools::resolve().expect("ffmpeg available for tests");
        let dir = folder();
        let sub = dir.join("Fünf 音");
        fs::create_dir_all(&sub).unwrap();
        engine::generate_tone(&tools, &dir.join("a.wav"), 1.0, 440, 44100).await.unwrap();
        fs::copy(dir.join("a.wav"), sub.join("e\u{301}t\u{e9} 🎧.wav")).unwrap();
        let flac = EncodeOptions { format: "flac".into(), ..Default::default() };
        engine::encode(&tools, &dir.join("a.wav"), &dir.join("a.flac"), &flac, None).await.unwrap();
        fs::write(dir.join("a.mp3"), b"mine").unwrap();
        fs::write(dir.join("bad.wav"), b"RIFF but not really").unwrap();
        engine::generate_tone(&tools, &dir.join("blip.wav"), 0.1, 440, 44100).await.unwrap();
        let before = contents(&dir);

        // Same folder in and out, and two sources that want the same name.
        assert_eq!(run(&tools, &dir, &dir, "a.wav", "mp3", None).await.unwrap().file_name, "a (2).mp3");
        assert_eq!(run(&tools, &dir, &dir, "a.flac", "mp3", None).await.unwrap().file_name, "a (3).mp3");
        assert_eq!(run(&tools, &dir, &dir, "a.wav", "wav", None).await.unwrap().file_name, "a (2).wav");
        assert!(run(&tools, &dir, &dir, "bad.wav", "mp3", None).await.unwrap_err().contains("unreadable"));

        // Subfolders are mirrored, names kept, loudness reached and measured on the file itself.
        let out = folder();
        let r = run(&tools, &dir, &out, "Fünf 音/e\u{301}t\u{e9} 🎧.wav", "flac", Some(-16.0)).await.unwrap();
        let made = out.join("Fünf 音").join("e\u{301}t\u{e9} 🎧.flac");
        assert_eq!(out.join(&r.file_name), made);
        assert!((r.loudness.unwrap() + 16.0).abs() < 0.15, "{r:?}");
        let measured = loudness::measure(&tools, &made).await.unwrap().integrated.unwrap();
        assert!((measured + 16.0).abs() < 0.15, "{measured}");
        // Surround goes to MP3 as stereo; the target counts for that.
        let wide = dir.join("wide.wav");
        let tone = crate::wav::read(&fs::read(dir.join("a.wav")).unwrap()).unwrap().channels.remove(0);
        fs::write(&wide, crate::wav::write(&vec![tone; 6], 44100)).unwrap();
        run(&tools, &dir, &out, "wide.wav", "mp3", Some(-16.0)).await.unwrap();
        fs::remove_file(wide).unwrap();
        let measured = loudness::measure(&tools, &out.join("wide.mp3")).await.unwrap().integrated.unwrap();
        assert!((measured + 16.0).abs() < 0.3, "{measured}");
        // Title and artist are kept, or replaced by what was asked for.
        let song = folder();
        let tags = Tags::new(Some("Lied"), Some("Zoë"));
        let source = EncodeOptions { tags: tags.clone(), ..EncodeOptions::of("flac") };
        engine::encode(&tools, &dir.join("a.wav"), &song.join("s.flac"), &source, None).await.unwrap();
        for format in ["m4a", "opus"] {
            let made = run(&tools, &song, &song, "s.flac", format, None).await.unwrap().file_name;
            assert_eq!(engine::probe(&tools, &song.join(made)).await.unwrap().tags, tags, "{format}");
        }
        let options = EncodeOptions { tags: Tags::new(None, Some("Ada")), ..EncodeOptions::of("mp3") };
        let job = Job { input: &song, rel: Path::new("s.flac"), output: &song, options: &options, target_lufs: None };
        convert(&tools, job, Scratch(folder()), &|_, _| {}, std::future::pending()).await.unwrap();
        assert_eq!(engine::probe(&tools, &song.join("s.mp3")).await.unwrap().tags, Tags::new(Some("Lied"), Some("Ada")));
        fs::remove_dir_all(song).unwrap();
        let r = run(&tools, &dir, &out, "blip.wav", "wav", Some(-16.0)).await.unwrap();
        assert!(r.unmeasurable && out.join("blip.wav").exists());

        // A 24-bit copy of the source holds the same samples.
        let (a, b) = (dir.join("x.wav"), dir.join("y.wav"));
        engine::decode_to_wav(&tools, &dir.join("a (2).wav"), &a, None, None).await.unwrap();
        engine::decode_to_wav(&tools, &dir.join("a.flac"), &b, None, None).await.unwrap();
        assert!(fs::read(&a).unwrap() == fs::read(&b).unwrap());
        fs::remove_file(a).unwrap();
        fs::remove_file(b).unwrap();

        let mut after = contents(&dir);
        for made in ["a (2).mp3", "a (3).mp3", "a (2).wav"] {
            assert!(after.remove(made).is_some_and(|c| !c.is_empty()), "{made}");
        }
        assert!(before == after, "{:?}", after.keys());
        assert_eq!(contents(&out).len(), 3);

        // A link in the output folder can't lead elsewhere; a missing folder is an error.
        #[cfg(unix)]
        {
            let away = folder();
            fs::remove_dir_all(out.join("Fünf 音")).unwrap();
            std::os::unix::fs::symlink(&away, out.join("Fünf 音")).unwrap();
            assert!(run(&tools, &dir, &out, "Fünf 音/e\u{301}t\u{e9} 🎧.wav", "mp3", None).await.is_err());
            assert!(contents(&away).is_empty());
            fs::remove_dir_all(away).unwrap();
        }
        fs::remove_dir_all(&out).unwrap();
        assert!(run(&tools, &dir, &out, "a.wav", "mp3", None).await.unwrap_err().contains("no longer there"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn converts_a_name_that_is_not_text() {
        use std::os::unix::ffi::OsStrExt;
        let tools = Tools::resolve().expect("ffmpeg available for tests");
        let dir = folder();
        engine::generate_tone(&tools, &dir.join("t.wav"), 0.5, 440, 44100).await.unwrap();
        fs::rename(dir.join("t.wav"), dir.join(OsStr::from_bytes(b"caf\xe9.wav"))).unwrap();
        let scan = scan(&dir, false, None).unwrap();
        let options = EncodeOptions { format: "mp3".into(), ..Default::default() };
        let job = Job { input: &dir, rel: &scan.files[0], output: &dir, options: &options, target_lufs: None };
        let r = convert(&tools, job, Scratch(folder()), &|_, _| {}, std::future::pending()).await.unwrap();
        assert_eq!(r.file_name, "caf\u{fffd}.mp3");
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn cancelling_leaves_nothing() {
        let tools = Tools::resolve().expect("ffmpeg available for tests");
        let (dir, out, scratch) = (folder(), folder(), folder());
        engine::generate_tone(&tools, &dir.join("long.wav"), 1200.0, 440, 48000).await.unwrap();
        let options = EncodeOptions { format: "mp3".into(), ..Default::default() };
        let job = Job { input: &dir, rel: Path::new("long.wav"), output: &out, options: &options, target_lufs: Some(-16.0) };
        let stop = tokio::time::sleep(std::time::Duration::from_millis(700));
        let started = std::time::Instant::now();
        let r = convert(&tools, job, Scratch(scratch.clone()), &|_, _| {}, stop).await;
        assert_eq!(r.unwrap_err(), "Cancelled");
        assert!(started.elapsed().as_secs() < 3);
        assert!(contents(&out).is_empty() && !scratch.exists());
        fs::remove_dir_all(dir).unwrap();
        fs::remove_dir_all(out).unwrap();
    }
}
