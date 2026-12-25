//! Crash recovery: a copy of the unsaved work, kept while the app runs.
//!
//! `<data dir>/audio-editor/recovery/<id>/` belongs to one running app and holds
//!   `lock`          locked for as long as the app lives; the system frees it even after a kill
//!   `<id>.f32`      audio, written once: blocks of planar 32-bit float samples, each with a CRC-32
//!   `project.json`  the rest of the project, replaced atomically; refers only to finished audio files
//! A normal quit deletes the folder. One that is found unlocked at start was left by a crash:
//! the UI offers it, and only `discard` deletes it.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

/// Samples per channel in one block of an audio file; `recovery.js` uses the same number.
pub const BLOCK: u64 = 1 << 18;
/// All recovery copies together stay below this.
pub const LIMIT: u64 = 8 << 30;
const HEADER: &str = "audio-editor-recovery 1 ";
const PROJECT: &str = "project.json";
/// A folder without a project may belong to an app that is just starting.
const EMPTY_AGE: Duration = Duration::from_secs(60);
const SYNC_EVERY: u64 = 32; // blocks

type Res<T> = Result<T, String>;

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct AudioSpec {
    pub channels: u64,
    pub frames: u64,
}

impl AudioSpec {
    fn valid(&self) -> bool {
        (1..=32).contains(&self.channels) && (1..=1 << 40).contains(&self.frames)
    }
    fn blocks(&self) -> u64 {
        self.frames.div_ceil(BLOCK)
    }
    fn block_bytes(&self, block: u64) -> u64 {
        self.frames.saturating_sub(block * BLOCK).min(BLOCK) * self.channels * 4
    }
    fn offset(&self, block: u64) -> u64 {
        block * (BLOCK * self.channels * 4 + 4)
    }
    fn file_bytes(&self) -> u64 {
        self.frames * self.channels * 4 + self.blocks() * 4
    }
}

/// The parts of the project that matter here; the UI owns the rest.
#[derive(Deserialize)]
struct Manifest {
    /// Nothing worth restoring, e.g. every track was deleted.
    #[serde(default)]
    empty: bool,
    #[serde(default)]
    summary: Value,
    files: BTreeMap<String, AudioSpec>,
}

struct Session {
    id: String,
    dir: PathBuf,
    lock: File,
    files: BTreeMap<String, AudioSpec>,
}

#[derive(Default)]
struct Slot {
    session: Option<Session>,
    closed: bool,
}

pub struct Recovery {
    root: PathBuf,
    limit: u64,
    slot: Mutex<Slot>,
}

#[derive(Debug, Serialize)]
pub struct Found {
    pub id: String,
    pub path: String,
    pub bytes: u64,
    pub summary: Value,
    /// Audio files that are missing or cut short.
    pub missing: usize,
    /// The project itself can't be read; nothing can be restored.
    pub damaged: bool,
}

#[derive(Debug, Serialize)]
pub struct Listing {
    pub folder: String,
    pub limit: u64,
    /// Space used by the running app's own copy.
    pub bytes: u64,
    pub sessions: Vec<Found>,
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        std::array::from_fn(|i| (0..8).fold(i as u32, |c, _| if c & 1 == 1 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 }))
    });
    !data.iter().fold(!0, |c, b| table[((c ^ *b as u32) & 0xff) as usize] ^ (c >> 8))
}

fn explain(e: io::Error) -> String {
    match e.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => "the disk is full".into(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => "its folder can't be written to".into(),
        _ => e.to_string(),
    }
}

/// Make a rename or a new file survive a power failure. Windows has no such call for folders.
fn sync_dir(dir: &Path) {
    if cfg!(unix) {
        let _ = File::open(dir).and_then(|d| d.sync_all());
    }
}

fn dir_bytes(dir: &Path) -> u64 {
    fs::read_dir(dir).map_or(0, |list| list.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum())
}

/// `None` when another app holds the folder.
fn lock(dir: &Path) -> Res<Option<File>> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))
        .map_err(explain)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(explain(e)),
    }
}

/// The project first: should this be interrupted, what is left no longer counts as a session.
fn delete(dir: &Path, lock: File) -> Res<()> {
    match fs::remove_file(dir.join(PROJECT)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(explain(e)),
        _ => {}
    }
    drop(lock); // Windows can't delete an open file
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(explain(e)),
        _ => Ok(()),
    }
}

fn parse_project(bytes: &[u8]) -> Option<(String, Manifest)> {
    let (head, body) = std::str::from_utf8(bytes).ok()?.split_once('\n')?;
    let crc = u32::from_str_radix(head.strip_prefix(HEADER)?, 16).ok()?;
    if crc != crc32(body.as_bytes()) {
        return None;
    }
    let manifest: Manifest = serde_json::from_str(body).ok()?;
    let sound = manifest.files.iter().all(|(id, spec)| valid_id(id) && spec.valid());
    sound.then(|| (body.to_string(), manifest))
}

fn read_project(dir: &Path) -> Option<(String, Manifest)> {
    parse_project(&fs::read(dir.join(PROJECT)).ok()?)
}

fn audio_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.f32"))
}

fn complete(dir: &Path, id: &str, spec: &AudioSpec) -> bool {
    fs::metadata(audio_path(dir, id)).is_ok_and(|m| m.len() == spec.file_bytes())
}

impl Recovery {
    pub fn new(root: PathBuf) -> Self {
        Recovery { root, limit: LIMIT, slot: Mutex::default() }
    }

    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn used(&self) -> u64 {
        fs::read_dir(&self.root).map_or(0, |list| list.flatten().map(|e| dir_bytes(&e.path())).sum())
    }

    /// Work left behind by apps that are gone. Changes nothing except sweeping folders that hold none.
    pub fn list(&self) -> Listing {
        let slot = self.slot();
        let current = slot.session.as_ref();
        let mut sessions = Vec::new();
        for entry in fs::read_dir(&self.root).into_iter().flatten().flatten() {
            let id = entry.file_name().to_string_lossy().into_owned();
            let dir = entry.path();
            if !valid_id(&id) || !entry.file_type().is_ok_and(|t| t.is_dir()) || current.is_some_and(|s| s.id == id) {
                continue;
            }
            // Before `lock` touches the folder.
            let fresh = entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| {
                SystemTime::now().duration_since(t).unwrap_or_default() < EMPTY_AGE
            });
            let has_project = dir.join(PROJECT).exists();
            if !has_project && fresh {
                continue;
            }
            let Ok(Some(lock)) = lock(&dir) else { continue };
            let project = read_project(&dir);
            if !has_project || project.as_ref().is_some_and(|(_, m)| m.empty) {
                let _ = delete(&dir, lock);
                continue;
            }
            let missing =
                project.as_ref().map_or(0, |(_, m)| m.files.iter().filter(|(id, spec)| !complete(&dir, id, spec)).count());
            sessions.push(Found {
                bytes: dir_bytes(&dir),
                path: dir.display().to_string(),
                missing,
                damaged: project.is_none(),
                summary: project.map_or(Value::Null, |(_, m)| m.summary),
                id,
            });
        }
        Listing {
            folder: self.root.display().to_string(),
            limit: self.limit,
            bytes: current.map_or(0, |s| dir_bytes(&s.dir)),
            sessions,
        }
    }

    /// Take over a session left by a crash: it becomes this app's own copy, so its data stays
    /// on disk the whole time. Returns the project.
    pub fn open(&self, id: &str) -> Res<String> {
        if !valid_id(id) {
            return Err("Unknown recovery copy".into());
        }
        let mut slot = self.slot();
        if let Some(own) = &slot.session {
            if own.dir.join(PROJECT).exists() {
                return Err("Other work is already open".into());
            }
        }
        let dir = self.root.join(id);
        if !dir.is_dir() {
            return Err("This recovery copy is no longer there".into());
        }
        let lock = lock(&dir)?.ok_or("This work is already open in another window")?;
        let (text, manifest) = read_project(&dir).ok_or("The recovery file is damaged and can't be read")?;
        if let Some(own) = slot.session.take() {
            let _ = delete(&own.dir, own.lock);
        }
        slot.session = Some(Session { id: id.into(), dir, lock, files: manifest.files });
        Ok(text)
    }

    /// One block of planar samples.
    pub fn read_audio(&self, id: &str, block: u64) -> Res<Vec<u8>> {
        let slot = self.slot();
        let session = slot.session.as_ref().ok_or("No recovery copy is open")?;
        let spec = session.files.get(id).filter(|s| block < s.blocks()).ok_or("Unknown recovery audio")?;
        let mut data = vec![0; spec.block_bytes(block) as usize + 4];
        let mut file = File::open(audio_path(&session.dir, id)).map_err(explain)?;
        file.seek(SeekFrom::Start(spec.offset(block))).map_err(explain)?;
        file.read_exact(&mut data).map_err(explain)?;
        let crc = data.split_off(data.len() - 4);
        if crc != crc32(&data).to_le_bytes() {
            return Err("damaged audio".into());
        }
        Ok(data)
    }

    fn create(&self) -> Res<Session> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = self.root.join(&id);
        fs::create_dir_all(&dir).map_err(explain)?;
        let lock = lock(&dir)?.ok_or("its folder is in use")?;
        Ok(Session { id, dir, lock, files: BTreeMap::new() })
    }

    /// This app's own folder, made when first needed or when someone deleted it.
    fn own<'a>(&self, slot: &'a mut Slot) -> Res<&'a mut Session> {
        if slot.closed {
            return Err("the app is closing".into());
        }
        if !slot.session.as_ref().is_some_and(|s| s.dir.is_dir()) {
            slot.session = Some(self.create()?);
        }
        slot.session.as_mut().ok_or_else(|| "no recovery folder".into())
    }

    /// Append one block (they come in order) and finish the file with the last one.
    pub fn write_audio(&self, id: &str, spec: AudioSpec, block: u64, data: &[u8]) -> Res<()> {
        if !valid_id(id) || !spec.valid() || block >= spec.blocks() || data.len() as u64 != spec.block_bytes(block) {
            return Err("invalid recovery audio".into());
        }
        let mut slot = self.slot();
        let session = self.own(&mut slot)?;
        let part = session.dir.join(format!("{id}.part"));
        let write = || -> Res<()> {
            if block == 0 && self.used() + spec.file_bytes() > self.limit {
                return Err(format!("it would need more than {} GB", self.limit >> 30));
            }
            let mut file = OpenOptions::new()
                .write(true)
                .create(block == 0)
                .truncate(block == 0)
                .open(&part)
                .map_err(explain)?;
            if file.seek(SeekFrom::End(0)).map_err(explain)? != spec.offset(block) {
                return Err("recovery audio out of order".into());
            }
            file.write_all(data).map_err(explain)?;
            file.write_all(&crc32(data).to_le_bytes()).map_err(explain)?;
            let last = block + 1 == spec.blocks();
            if last || (block + 1).is_multiple_of(SYNC_EVERY) {
                file.sync_all().map_err(explain)?;
            }
            drop(file);
            if last {
                fs::rename(&part, audio_path(&session.dir, id)).map_err(explain)?;
                sync_dir(&session.dir);
            }
            Ok(())
        };
        write().inspect_err(|_| {
            let _ = fs::remove_file(&part);
        })
    }

    /// Replace the project. Refused unless all audio it refers to is safely stored.
    pub fn save(&self, project: &str) -> Res<()> {
        let text = format!("{HEADER}{:08x}\n{project}", crc32(project.as_bytes()));
        let (_, manifest) = parse_project(text.as_bytes()).ok_or("invalid recovery project")?;
        let mut slot = self.slot();
        let session = self.own(&mut slot)?;
        // Audio that was already lost when a damaged session was restored can't be demanded again.
        let lost = |id: &str| session.files.contains_key(id);
        if manifest.files.iter().any(|(id, spec)| !complete(&session.dir, id, spec) && !lost(id)) {
            return Err("recovery audio is missing".into());
        }
        let tmp = session.dir.join("project.tmp");
        let write = || -> io::Result<()> {
            let mut file = File::create(&tmp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, session.dir.join(PROJECT))
        };
        write().map_err(|e| {
            let _ = fs::remove_file(&tmp);
            explain(e)
        })?;
        sync_dir(&session.dir);
        Ok(())
    }

    /// Delete audio that is neither in `keep` nor used by the stored project.
    /// Returns what is left, so the UI knows what it need not write again.
    pub fn prune(&self, keep: &[String]) -> Vec<String> {
        let slot = self.slot();
        let Some(session) = &slot.session else { return Vec::new() };
        let stored = match read_project(&session.dir) {
            Some((_, manifest)) => manifest.files,
            None if session.dir.join(PROJECT).exists() => return Vec::new(), // unreadable: touch nothing
            None => BTreeMap::new(),
        };
        let keep: HashSet<&str> = keep.iter().chain(stored.keys()).map(String::as_str).collect();
        let mut left = Vec::new();
        for entry in fs::read_dir(&session.dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            match name.strip_suffix(".f32") {
                Some(id) if keep.contains(id) => left.push(id.to_string()),
                Some(_) => drop(fs::remove_file(entry.path())),
                None if name.ends_with(".part") => drop(fs::remove_file(entry.path())),
                None => {}
            }
        }
        left
    }

    /// Delete one session because the user said so.
    pub fn discard(&self, id: &str) -> Res<()> {
        let dir = self.root.join(id);
        let slot = self.slot();
        if !valid_id(id) || slot.session.as_ref().is_some_and(|s| s.id == id) {
            return Err("Unknown recovery copy".into());
        }
        if !dir.is_dir() {
            return Ok(());
        }
        delete(&dir, lock(&dir)?.ok_or("This work is open in another window")?)
    }

    /// Delete this app's own copy.
    pub fn clear(&self) -> Res<()> {
        self.slot().session.take().map_or(Ok(()), |s| delete(&s.dir, s.lock))
    }

    /// Let go of this app's own copy without deleting it: the page was reloaded or restoring failed.
    pub fn release(&self) {
        self.slot().session = None;
    }

    /// The app is about to end. Only a normal quit deletes the copy.
    pub fn close(&self, normal: bool) {
        self.slot().closed = true;
        if normal {
            let _ = self.clear();
            let _ = fs::remove_dir(&self.root); // only works when empty
        } else {
            self.release();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "0123456789abcdef0123456789abcdef";
    const B: &str = "fedcba9876543210fedcba9876543210";

    fn root() -> PathBuf {
        std::env::temp_dir().join(format!("ae-recovery-{}", uuid::Uuid::new_v4().simple()))
    }

    /// Bytes for `spec`, different in every block.
    fn audio(spec: AudioSpec, block: u64) -> Vec<u8> {
        (0..spec.block_bytes(block)).map(|i| (i * 7 + block * 13) as u8).collect()
    }

    fn write(r: &Recovery, id: &str, spec: AudioSpec) -> Res<()> {
        (0..spec.blocks()).try_for_each(|b| r.write_audio(id, spec, b, &audio(spec, b)))
    }

    fn project(ids: &[(&str, AudioSpec)]) -> String {
        let files: serde_json::Map<String, Value> = ids
            .iter()
            .map(|(id, s)| (id.to_string(), serde_json::json!({ "channels": s.channels, "frames": s.frames })))
            .collect();
        serde_json::json!({ "summary": { "name": "Träck" }, "files": files }).to_string()
    }

    /// Release, and wait until the lock is free: a program that another test starts at the same
    /// moment shares the open file for an instant.
    fn let_go(r: &Recovery) {
        let dir = r.slot().session.as_ref().map(|s| s.dir.clone());
        r.release();
        let Some(dir) = dir else { return };
        for _ in 0..500 {
            if matches!(lock(&dir), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("still locked");
    }

    const LONG: AudioSpec = AudioSpec { channels: 2, frames: BLOCK * 2 + 5 };
    const SHORT: AudioSpec = AudioSpec { channels: 1, frames: 1 };

    #[test]
    fn crc_is_the_standard_one() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn a_crashed_session_is_offered_and_taken_over() {
        let root = root();
        let crashed = Recovery::new(root.clone());
        write(&crashed, A, LONG).unwrap();
        write(&crashed, B, SHORT).unwrap();
        let text = project(&[(A, LONG), (B, SHORT)]);
        crashed.save(&text).unwrap();

        // While it runs, a second app neither sees nor touches it.
        let next = Recovery::new(root.clone());
        assert!(next.list().sessions.is_empty());
        let id = crashed.slot().session.as_ref().unwrap().id.clone();
        assert!(next.open(&id).unwrap_err().contains("another window"));
        assert!(next.discard(&id).is_err());

        let_go(&crashed); // what the system does when a process dies
        let found = next.list().sessions;
        assert_eq!((found.len(), found[0].missing, found[0].damaged), (1, 0, false));
        assert_eq!(found[0].summary["name"], "Träck");
        assert_eq!(next.open(&id).unwrap(), text);
        for block in 0..LONG.blocks() {
            assert_eq!(next.read_audio(A, block).unwrap(), audio(LONG, block));
        }
        assert_eq!(next.read_audio(B, 0).unwrap(), audio(SHORT, 0));
        assert!(next.read_audio(A, LONG.blocks()).is_err());

        // Taken over: hidden from a third app, still complete, gone after a normal quit.
        assert!(Recovery::new(root.clone()).list().sessions.is_empty());
        next.save(&project(&[(A, LONG)])).unwrap();
        assert_eq!(next.prune(&[]), [A]);
        next.close(true);
        assert!(!root.exists());
        assert!(next.save(&text).is_err() && !root.exists()); // a late write can't bring it back
    }

    #[test]
    fn closing_without_a_quit_keeps_the_work() {
        let root = root();
        let app = Recovery::new(root.clone());
        write(&app, B, SHORT).unwrap();
        app.save(&project(&[(B, SHORT)])).unwrap();
        app.close(false);
        assert_eq!(Recovery::new(root.clone()).list().sessions.len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn half_written_audio_never_enters_a_project() {
        let root = root();
        let app = Recovery::new(root.clone());
        app.write_audio(A, LONG, 0, &audio(LONG, 0)).unwrap();
        assert!(app.save(&project(&[(A, LONG)])).unwrap_err().contains("missing"));
        assert!(app.write_audio(A, LONG, 2, &audio(LONG, 2)).is_err()); // skips a block
        assert!(app.write_audio("../../evil", SHORT, 0, &[0; 4]).is_err());
        assert!(app.save("{}").is_err() && app.save("not json").is_err());

        // The stored project survives, with its audio, whatever comes after it.
        write(&app, B, SHORT).unwrap();
        app.save(&project(&[(B, SHORT)])).unwrap();
        write(&app, A, LONG).unwrap();
        assert_eq!(app.prune(&[]), [B]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn damage_is_reported() {
        let root = root();
        let app = Recovery::new(root.clone());
        write(&app, A, LONG).unwrap();
        write(&app, B, SHORT).unwrap();
        app.save(&project(&[(A, LONG), (B, SHORT)])).unwrap();
        let dir = app.slot().session.as_ref().unwrap().dir.clone();
        let id = app.slot().session.as_ref().unwrap().id.clone();
        let_go(&app);

        // One flipped byte spoils one block, not the others.
        let path = audio_path(&dir, A);
        let mut bytes = fs::read(&path).unwrap();
        bytes[LONG.offset(1) as usize + 9] ^= 1;
        fs::write(&path, &bytes).unwrap();
        fs::remove_file(audio_path(&dir, B)).unwrap();
        assert_eq!(app.list().sessions[0].missing, 1);
        app.open(&id).unwrap();
        assert!(app.read_audio(A, 0).is_ok() && app.read_audio(A, 1).is_err() && app.read_audio(A, 2).is_ok());
        assert!(app.read_audio(B, 0).is_err());
        app.save(&project(&[(A, LONG), (B, SHORT)])).unwrap(); // editing goes on
        let_go(&app);

        // A project that is cut short, altered or empty can't be opened, and is not deleted either.
        let path = dir.join(PROJECT);
        let good = fs::read(&path).unwrap();
        let mut altered = good.clone();
        *altered.last_mut().unwrap() ^= 1;
        for bad in [&good[..good.len() / 2], &altered[..], b"", b"\xff\xfe\n"] {
            fs::write(&path, bad).unwrap();
            let found = app.list().sessions;
            assert!(found.len() == 1 && found[0].damaged);
            assert!(app.open(&id).unwrap_err().contains("damaged"));
            assert!(path.exists());
        }
        app.discard(&id).unwrap();
        assert!(!dir.exists() && app.list().sessions.is_empty());
        assert!(app.discard("..").is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stays_below_the_limit() {
        let root = root();
        let mut app = Recovery::new(root.clone());
        app.limit = LONG.file_bytes() + 100;
        write(&app, A, LONG).unwrap();
        assert!(write(&app, B, LONG).unwrap_err().contains("more than"));
        assert_eq!(app.prune(&[A.into()]), [A]);
        assert!(app.prune(&[]).is_empty());
        write(&app, B, LONG).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    /// Windows opens a folder only when asked for it explicitly.
    #[cfg(windows)]
    fn folder(dir: &Path) -> File {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(dir).unwrap()
    }
    #[cfg(not(windows))]
    fn folder(dir: &Path) -> File {
        File::open(dir).unwrap()
    }

    #[test]
    fn folders_without_work_are_swept() {
        let root = root();
        let app = Recovery::new(root.clone());
        write(&app, B, SHORT).unwrap();
        let_go(&app);
        let dirs = || fs::read_dir(&root).unwrap().count();
        assert!(app.list().sessions.is_empty());
        assert_eq!(dirs(), 1); // may belong to an app that is starting
        let old = SystemTime::now() - EMPTY_AGE * 2;
        let dir = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
        folder(&dir).set_modified(old).unwrap();
        app.list();
        assert_eq!(dirs(), 0);
        app.save(r#"{"empty":true,"files":{}}"#).unwrap();
        let_go(&app);
        assert!(app.list().sessions.is_empty());
        assert_eq!(dirs(), 0);
        fs::remove_dir_all(root).unwrap();
    }
}
