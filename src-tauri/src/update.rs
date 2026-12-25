//! Tells whether GitHub has a newer release and leads there. Nothing is
//! downloaded or installed. Keep this file the same in every app.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::suite;

const OWNER: &str = "JustSomeInu";

/// The number of the newest release if it is newer than `current`. Being
/// offline or finding no release is no reason to bother anyone.
pub fn check(repo: &str, current: &str) -> Option<String> {
    ask(&format!("https://api.github.com/repos/{OWNER}/{repo}/releases/latest"), repo, current)
}

fn ask(url: &str, repo: &str, current: &str) -> Option<String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).build().into();
    let mut answer = agent.get(url).header("User-Agent", repo).header("Accept", "application/vnd.github+json").call().ok()?;
    let release: serde_json::Value = serde_json::from_str(&answer.body_mut().read_to_string().ok()?).ok()?;
    let newest = release["tag_name"].as_str()?.trim_start_matches('v');
    (parts(newest)? > parts(current)?).then(|| newest.to_string())
}

/// "1.2.3" as numbers. Anything else, such as a test version, is not compared.
fn parts(version: &str) -> Option<[u64; 3]> {
    let mut numbers = version.split('.').map(|n| n.parse().ok());
    let found = [numbers.next()??, numbers.next()??, numbers.next()??];
    numbers.next().is_none().then_some(found)
}

/// Opens Smithy Hub, which installs updates, or else the page of the newest
/// release in the browser. `notes` is the folder of `suite.rs`.
pub fn open_page(repo: &str, notes: Option<PathBuf>) {
    if notes.is_some_and(|dir| suite::start(&dir, suite::HUB).is_ok()) {
        return;
    }
    let url = format!("https://github.com/{OWNER}/{repo}/releases/latest");
    let mut command = if cfg!(target_os = "macos") {
        Command::new("/usr/bin/open")
    } else if cfg!(windows) {
        let mut c = Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        Command::new("xdg-open")
    };
    command.arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    suite::own_libraries_out(&mut command);
    if let Ok(mut child) = command.spawn() {
        std::thread::spawn(move || child.wait());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    #[test]
    fn versions_are_compared_as_numbers() {
        assert!(parts("1.10.0") > parts("1.9.9") && parts("2.0.0") > parts("1.99.99"));
        assert_eq!(parts("1.0.0"), Some([1, 0, 0]));
        for odd in ["1.0", "1.0.0-beta", "1.0.0.1", "", "isnet"] {
            assert_eq!(parts(odd), None, "{odd}");
        }
    }

    /// What a server that answers like this leads to, in version 1.0.0.
    fn answered(status: &str, body: &str) -> Option<String> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let answer = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        std::thread::spawn(move || {
            let (mut out, _) = listener.accept().unwrap();
            let lines = BufReader::new(out.try_clone().unwrap()).lines();
            lines.map(Result::unwrap).take_while(|l| !l.is_empty()).for_each(drop);
            out.write_all(answer.as_bytes()).unwrap();
        });
        ask(&url, "test", "1.0.0")
    }

    #[test]
    fn only_a_newer_release_is_told() {
        assert_eq!(answered("200 OK", r#"{"tag_name":"v1.1.0"}"#), Some("1.1.0".into()));
        assert_eq!(answered("200 OK", r#"{"tag_name":"v1.0.0"}"#), None);
        assert_eq!(answered("200 OK", r#"{"tag_name":"v0.9.0"}"#), None);
        assert_eq!(answered("404 Not Found", r#"{"message":"Not Found"}"#), None);
        assert_eq!(answered("200 OK", "not json"), None);
    }
}
