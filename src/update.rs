//! Self-update from GitHub Releases: once a day, if the latest release is newer, download the exe,
//! check it against the release's .sha256, stage it as `<exe>.new` and ask the UI thread to swap and restart.
use crate::http;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const REPO: &str = "/repos/k22pr/floating-ai-usage/releases/latest";
const EXE: &str = "floating-ai-usage.exe";
const EXE_MAX: usize = 16 * 1024 * 1024;
/// Hosts a release download may go through (github.com redirects to a signed asset URL).
const HOSTS: [&str; 4] = ["api.github.com", "github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"];

pub static ENABLED: AtomicBool = AtomicBool::new(true);

/// "v0.4.0" newer than "0.3.0"? Numeric, dot by dot; anything unparsable is not newer.
pub fn newer(tag: &str, current: &str) -> bool {
    let v = |s: &str| s.trim_start_matches('v').split('.').map(|p| p.parse::<u64>().ok()).collect::<Option<Vec<_>>>();
    matches!((v(tag), v(current)), (Some(a), Some(b)) if a > b)
}

/// Latest release JSON → (tag, exe URL, .sha256 URL).
pub fn parse_release(body: &str) -> Option<(String, String, String)> {
    let v: Value = serde_json::from_str(body).ok()?;
    let url = |name: &str| {
        v["assets"].as_array()?.iter().find(|a| a["name"] == name)?["browser_download_url"].as_str().map(String::from)
    };
    Some((v["tag_name"].as_str()?.to_string(), url(EXE)?, url(&format!("{EXE}.sha256"))?))
}

/// "https://host/path?q" → (host, path), only for the GitHub hosts above.
pub fn split_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_at(rest.find('/')?);
    HOSTS.contains(&host).then_some((host, path))
}

/// First 64 hex chars of a `sha256sum` line.
pub fn expected_sha(text: &str) -> Option<String> {
    let h: String = text.chars().take(64).collect::<String>().to_ascii_lowercase();
    (h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit())).then_some(h)
}

pub fn sha256_hex(data: &[u8]) -> String {
    use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
    let mut out = [0u8; 32];
    let _ = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) };
    out.iter().map(|b| format!("{b:02x}")).collect()
}

/// GET following up to 3 redirects, every hop HTTPS on an allowed host.
fn fetch(url: &str, max: usize) -> Option<Vec<u8>> {
    let ua = format!("User-Agent: floating-ai-usage/{}\r\nAccept: application/octet-stream\r\n", env!("CARGO_PKG_VERSION"));
    let mut url = url.to_string();
    for _ in 0..4 {
        let (host, path) = split_url(&url)?;
        let (code, body, _, location) = http::get_public(host, path, &ua, max).ok()?;
        match code {
            200 => return Some(body),
            301 | 302 | 303 | 307 | 308 => url = location?,
            _ => return None,
        }
    }
    None
}

pub fn exe_path() -> Option<PathBuf> {
    std::env::current_exe().ok()
}

/// One check: Some(tag) when a newer, verified exe has been staged next to ours as `<exe>.new`.
fn check() -> Option<String> {
    let ua = format!("User-Agent: floating-ai-usage/{}\r\nAccept: application/vnd.github+json\r\n", env!("CARGO_PKG_VERSION"));
    let (code, body, ..) = http::get_public("api.github.com", REPO, &ua, 1024 * 1024).ok()?;
    let (tag, exe_url, sha_url) = (code == 200).then(|| parse_release(&String::from_utf8_lossy(&body))).flatten()?;
    if !newer(&tag, env!("CARGO_PKG_VERSION")) {
        return None;
    }
    let want = expected_sha(&String::from_utf8_lossy(&fetch(&sha_url, 4096)?))?;
    // the release is this very exe (a tag pushed without bumping Cargo.toml): don't loop download → restart
    if std::fs::read(exe_path()?).is_ok_and(|me| sha256_hex(&me) == want) {
        return None;
    }
    let exe = fetch(&exe_url, EXE_MAX)?;
    if !exe.starts_with(b"MZ") || sha256_hex(&exe) != want {
        return None;
    }
    let staged = exe_path()?.with_extension("exe.new");
    std::fs::write(&staged, &exe).ok()?;
    Some(tag)
}

/// Background checker: a minute after start, then every 24 h. `ready` runs once an update is staged.
pub fn start(ready: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(60));
        loop {
            if ENABLED.load(Ordering::Relaxed) && check().is_some() {
                return ready();
            }
            std::thread::sleep(Duration::from_secs(24 * 3600));
        }
    });
}

/// UI thread: put the staged exe in place (the running one is renamed to `.old`, which Windows allows) and return
/// the path to launch. Undone if any step fails.
pub fn swap() -> Option<PathBuf> {
    let exe = exe_path()?;
    let (new, old) = (exe.with_extension("exe.new"), exe.with_extension("exe.old"));
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old).ok()?;
    if std::fs::rename(&new, &exe).is_err() {
        let _ = std::fs::rename(&old, &exe);
        return None;
    }
    Some(exe)
}

/// After an update the previous exe is left as `.old`; remove it once it has exited.
pub fn cleanup() {
    if let Some(exe) = exe_path() {
        let _ = std::fs::remove_file(exe.with_extension("exe.old"));
        let _ = std::fs::remove_file(exe.with_extension("exe.new"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn versions() {
        assert!(newer("v0.4.0", "0.3.0") && newer("v0.10.0", "0.9.9") && newer("v1.0", "0.9.9"));
        assert!(!newer("v0.3.0", "0.3.0") && !newer("v0.2.9", "0.3.0") && !newer("v0.4.0-beta", "0.3.0") && !newer("latest", "0.3.0"));
    }
    #[test] fn release_assets() {
        let j = r#"{"tag_name":"v0.4.0","assets":[
            {"name":"floating-ai-usage.exe.sha256","browser_download_url":"https://github.com/k22pr/floating-ai-usage/releases/download/v0.4.0/floating-ai-usage.exe.sha256"},
            {"name":"floating-ai-usage.exe","browser_download_url":"https://github.com/k22pr/floating-ai-usage/releases/download/v0.4.0/floating-ai-usage.exe"}]}"#;
        let (tag, exe, sha) = parse_release(j).unwrap();
        assert_eq!(tag, "v0.4.0");
        assert!(exe.ends_with("/floating-ai-usage.exe") && sha.ends_with(".sha256"));
        assert_eq!(parse_release(r#"{"tag_name":"v0.4.0","assets":[]}"#), None);
    }
    #[test] fn only_github_https() {
        assert_eq!(split_url("https://github.com/a/b?x=1"), Some(("github.com", "/a/b?x=1")));
        assert_eq!(split_url("https://release-assets.githubusercontent.com/x"), Some(("release-assets.githubusercontent.com", "/x")));
        assert_eq!(split_url("http://github.com/a"), None);
        assert_eq!(split_url("https://evil.example/a"), None);
        assert_eq!(split_url("https://github.com.evil.example/a"), None);
    }
    #[test] fn checksum() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let line = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD *floating-ai-usage.exe\n";
        assert_eq!(expected_sha(line).as_deref(), Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        assert_eq!(expected_sha("nope"), None);
    }
}
