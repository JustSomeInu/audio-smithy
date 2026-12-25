//! Every text of the app has a German entry in `frontend/de.js`, with the same placeholders, and
//! no entry is left over.

use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The same in German.
const SAME: &[&str] = &["M", "S", "Name", "Clip", "Export", "English", "Deutsch", "Mute", "Solo"];

/// Answers to calls the page never makes; nobody sees them.
const INTERNAL: &[&str] = &[
    "expected raw binary audio in the request body", "missing effect name", "params must be a JSON object", "missing reduction",
    "missing audio id", "missing audio format", "not in self-test mode", "invalid subfolder", "ffmpeg stdout unavailable",
    "unsupported sample rate or channel count", "duration must be between 0 and 3600 seconds", "invalid recovery audio",
    "recovery audio out of order", "invalid recovery project", "recovery audio is missing", "no recovery folder",
    "the app is closing", "damaged audio", "could not create scratch folder: {}", "Unknown recovery audio", "Unknown effect: {}",
    "expected 32-bit float WAV audio", "normalize produced {} dB", "Effect must be one of {}", "Empty audio body", "{stem} ({n}).{ext}", "{stem} ({n}).srt", "Unknown kind of text",
    // What captions.rs leaves out of the text.
    "thanks for watching!", "untertitel im auftrag des", "untertitel von stephanie geiges",
];

const TEXT: &str = r#""((?:[^"\\]|\\(?s:.))*)""#;

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// The folder of the page.
fn page() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../frontend")
}

fn code_of(dir: &Path, extension: &str) -> Vec<String> {
    let files = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path());
    files.filter(|p| p.extension().is_some_and(|e| e == extension) && !p.ends_with("language_tests.rs")).map(|p| read(&p)).collect()
}

fn unescape(raw: &str) -> String {
    let continued = Regex::new(r"\\\n\s*").unwrap().replace_all(raw, "").into_owned();
    continued.replace("\\\"", "\"").replace("\\n", "\n").replace("\\\\", "\\")
}

fn find(pattern: &str, text: &str) -> Vec<String> {
    let groups = |c: regex::Captures| c.iter().skip(1).flatten().map(|m| unescape(m.as_str())).collect::<Vec<_>>();
    Regex::new(pattern).unwrap().captures_iter(text).flat_map(groups).collect()
}

fn dictionary() -> BTreeMap<String, String> {
    let entry = Regex::new(r#"(?m)^  "((?:[^"\\]|\\.)*)":\s+"((?:[^"\\]|\\.)*)",$"#).unwrap();
    let text = read(&page().join("de.js"));
    let found: Vec<_> = entry.captures_iter(&text).map(|c| (unescape(&c[1]), unescape(&c[2]))).collect();
    let entries = text.lines().filter(|l| l.starts_with("  \"") && !l.contains("use strict")).count();
    let map: BTreeMap<_, _> = found.iter().cloned().collect();
    assert_eq!((found.len(), map.len()), (entries, entries), "an entry is written differently or twice");
    map
}

/// The texts and labels in a piece of HTML, as `textsOf` in i18n.js finds them.
fn html_texts(html: &str) -> Vec<String> {
    let html = Regex::new(r"(?s)<!--.*?-->").unwrap().replace_all(html, "").into_owned();
    let mut found = find(r#"(?:data-tip|title|placeholder|aria-label)="([^"]*)""#, &html);
    // What a script fills in is looked at in the script.
    found.extend(find(r"\$\{\w+ \? L?\(?\x22([^\x22]+)\x22\)? : L?\(?\x22([^\x22]+)\x22\)?\}", &html));
    let html = Regex::new(r"\$\{[^{}]*(?:\{[^{}]*\}[^{}]*)*\}").unwrap().replace_all(&html, "").into_owned();
    found.extend(find(r">([^<>]+)<", &html));
    let plain = |s: String| s.split_whitespace().collect::<Vec<_>>().join(" ").replace("&amp;", "&");
    found.into_iter().map(plain).filter(|s| s.chars().any(char::is_alphabetic)).collect()
}

/// Everything the page and its scripts say.
fn page_texts() -> BTreeSet<String> {
    let html = read(&page().join("index.html"));
    let mut found = html_texts(html.split_once("<body>").unwrap().1);
    let template = Regex::new(r"(?s)innerHTML = `(.*?)`;").unwrap();
    for code in code_of(&page(), "js") {
        found.extend(find(&format!(r"\b[LN]\({TEXT}"), &code));
        found.extend(find(&format!(r"\bLn\((?:[^,()]|\([^()]*\))*, {TEXT}, {TEXT}"), &code));
        found.extend(template.captures_iter(&code).flat_map(|c| html_texts(&c[1])));
    }
    // Formats and units are no words.
    let value = Regex::new(r"^(.|WAV|MP3|FLAC|M4A|M4A \(AAC\)|Opus|[\d+]+ (Hz|kbps)|[\d-]+-bit( PCM)?|s|dB|.* · (24-bit|\d+ kbps)|WAV · MP3.*|…|one …|\{n\} …)$").unwrap();
    found.into_iter().filter(|s| !value.is_match(s)).collect()
}

/// A text with its placeholders blanked out: names differ between Rust and JavaScript.
fn shape(text: &str) -> String {
    Regex::new(r"(\{[^{}]*\})+").unwrap().replace_all(text.trim(), "{}").into_owned()
}

/// What the backend tells the user.
fn messages() -> BTreeSet<String> {
    let tests = Regex::new(r"(?s)\n#\[cfg\(test\)\]\nmod tests \{.*").unwrap();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let code: String = code_of(&dir, "rs").iter().map(|c| tests.replace(c, "").into_owned()).collect();
    let mut found = BTreeSet::new();
    for start in [
        r"Err\(",
        r"failed\(",
        r"ok_or\(",
        r"\|[^|\n]*\|\s*\{?\s*",
        r"else \{ ",
        r"=> ",
        r"get_or_insert\(",
        r"io::Error::other\(",
        r"ErrorKind::NotFound, ",
        r"\bconst (?:NO_\w+|UNMEASURABLE): &str = ",
        r"\n\s+",
    ] {
        found.extend(find(&format!(r"{start}(?:format!\()?{TEXT}\s*(?:\.into\(\)|\.to_string\(\)|\)|,|;)"), &code));
    }
    // Sentences only: neither names nor arguments nor filters.
    let sentence = Regex::new(r"^[A-Z'{a-z][^=\[;]*[a-z}'] [^=\[;]*[a-z]{2,}[^=\[;]*$").unwrap();
    found.retain(|s| sentence.is_match(s) && !s.contains(".exe") && !INTERNAL.iter().any(|i| shape(i) == shape(s)));
    found
}

#[test]
fn every_text_has_a_german_entry() {
    let de = dictionary();
    let shapes: BTreeSet<String> = de.keys().map(|k| shape(k)).collect();
    let mut missing: Vec<String> = page_texts().into_iter().filter(|k| !de.contains_key(k) && !SAME.contains(&&**k)).collect();
    missing.extend(messages().into_iter().filter(|m| !shapes.contains(&shape(m))));
    assert!(missing.is_empty(), "without a German entry:\n{}", missing.join("\n"));
}

#[test]
fn placeholders_are_the_same_in_german() {
    let names = |s: &str| find(r"\{(\w+)\}", s).into_iter().collect::<BTreeSet<_>>();
    for (key, text) in dictionary() {
        assert_eq!(names(&key), names(&text), "{key}");
        assert!(!text.trim().is_empty() && text.trim() == text, "{key}");
    }
}

#[test]
fn no_entry_is_left_over() {
    let messages: BTreeSet<String> = messages().iter().map(|s| shape(s)).collect();
    let used = page_texts();
    let unused: Vec<String> = dictionary().into_keys().filter(|k| !used.contains(k) && !messages.contains(&shape(k))).collect();
    assert!(unused.is_empty(), "not used any more:\n{}", unused.join("\n"));
}
