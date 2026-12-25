//! The text behind "Copy error report": what is needed to look into a problem, without file
//! names, folders or anything else that says what the user is working on.

use std::collections::BTreeMap;
use std::path::Path;

/// Builds the report. `files` are paths the error may mention by name.
pub fn build(error: &str, files: &[String], context: &BTreeMap<String, String>) -> String {
    let mut out = format!("{} {}\n{}\n\nError: {}\n", "Audio Smithy", env!("CARGO_PKG_VERSION"), system(), scrub(error, files));
    for (key, value) in context {
        out.push_str(&format!("{key}: {}\n", scrub(value, files)));
    }
    out
}

fn scrub(text: &str, files: &[String]) -> String {
    let mut text = without_paths(text);
    let mut names: Vec<&str> = files.iter().map(|f| f.rsplit(['/', '\\']).next().unwrap_or(f)).filter(|n| n.len() > 2).collect();
    // Longer names first, as one can be the end of another.
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    for name in names {
        text = text.replace(name, &stand_in(name));
    }
    text
}

fn stand_in(name: &str) -> String {
    match Path::new(name).extension() {
        Some(e) => format!("<file>.{}", e.to_string_lossy()),
        None => "<file>".to_string(),
    }
}

/// Replaces every absolute path. One ends at `": "`, `"; "`, a line's end or the text's end,
/// as names may have spaces in them.
fn without_paths(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = path_start(rest) {
        out.push_str(&rest[..at]);
        let path = &rest[at..];
        let end = [": ", "; ", "\n"].iter().filter_map(|e| path.find(e)).min().unwrap_or(path.len());
        out.push_str(&stand_in(path[..end].rsplit(['/', '\\']).next().unwrap_or("")));
        rest = &path[end..];
    }
    out + rest
}

fn path_start(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    (0..bytes.len()).find(|&i| {
        let begins = i == 0 || bytes[i - 1].is_ascii_whitespace() || b"\"'(<=".contains(&bytes[i - 1]);
        let after = |n: usize| bytes.get(i + n).copied().unwrap_or(b' ');
        let unix = bytes[i] == b'/' && !after(1).is_ascii_whitespace();
        let share = bytes[i] == b'\\' && after(1) == b'\\';
        let drive = bytes[i].is_ascii_alphabetic() && after(1) == b':' && matches!(after(2), b'\\' | b'/');
        begins && (unix || share || drive)
    })
}

/// System name and version. Starts a small program on macOS and Windows.
fn system() -> String {
    let name = system_name().unwrap_or_else(|| "unknown".into());
    format!("{name} ({} {})", std::env::consts::OS, std::env::consts::ARCH)
}

#[cfg(target_os = "macos")]
fn system_name() -> Option<String> {
    let out = std::process::Command::new("/usr/bin/sw_vers").arg("-productVersion").output().ok()?;
    Some(format!("macOS {}", String::from_utf8_lossy(&out.stdout).trim()))
}

#[cfg(windows)]
fn system_name() -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("cmd.exe").args(["/c", "ver"]).creation_flags(CREATE_NO_WINDOW).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn system_name() -> Option<String> {
    let text = std::fs::read_to_string("/etc/os-release").ok()?;
    let line = text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME="))?;
    Some(line.trim_matches('"').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_went_wrong_but_not_on_what() {
        let files = ["/home/jane/Trip/Jane at the sea.jpg".to_string()];
        let context = BTreeMap::from([("Format".to_string(), "webp".to_string())]);
        let error = "cannot write /home/jane/My Trip/Jane at the sea_1.webp: No space left (os error 28); \
                     Jane at the sea.jpg: broken; cannot open D:\\Clients\\Doe 1\\a.png; cannot open \\\\nas\\Doe";
        let text = build(error, &files, &context);
        assert!(text.starts_with(concat!("Audio Smithy ", env!("CARGO_PKG_VERSION"), "\n")));
        let clean = "Error: cannot write <file>.webp: No space left (os error 28); <file>.jpg: broken; cannot open <file>.png; cannot open <file>\nFormat: webp\n";
        assert!(text.contains(clean), "{text}");
        assert!(text.contains(std::env::consts::ARCH));
        assert_eq!(without_paths("rewritten (JPEG / PNG), 1/2 done, é"), "rewritten (JPEG / PNG), 1/2 done, é");
    }
}
