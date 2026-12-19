//! Self-update from GitHub Releases: once a day, if the latest release is newer, download the exe, check it
//! against the release's .sha256 and its .sig (ECDSA P-256 over the SHA-256, made offline with the maintainer's
//! key, so a hijacked GitHub account or CI can't ship an update), stage it as `<exe>.new` and ask the UI thread
//! to swap and restart.
use crate::http;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const REPO: &str = "/repos/k22pr/floating-ai-usage/releases/latest";
const EXE: &str = "floating-ai-usage.exe";
const EXE_MAX: usize = 16 * 1024 * 1024;
/// Hosts a release download may go through (github.com redirects to a signed asset URL).
const HOSTS: [&str; 4] = ["api.github.com", "github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"];

/// Release signing public key (X ‖ Y, P-256). The private half never leaves the maintainer's PC (`examples/sign.rs`).
const PUBKEY: [u8; 64] = [
    0x6e, 0x83, 0x86, 0xed, 0xfa, 0x4e, 0x51, 0x7a, 0xe5, 0x81, 0x39, 0x31, 0x45, 0x75, 0xca, 0x16,
    0x01, 0xab, 0x3d, 0x69, 0x68, 0x7a, 0x7e, 0x5e, 0xf2, 0x97, 0xf9, 0x9e, 0x8a, 0xd4, 0xd4, 0xa2,
    0x30, 0x58, 0xca, 0x5e, 0x54, 0x20, 0x0e, 0x4f, 0x6b, 0x4f, 0x25, 0x32, 0xd9, 0xee, 0x9e, 0x8f,
    0x9d, 0xf8, 0x6c, 0xd2, 0x88, 0x41, 0x07, 0xbc, 0x74, 0xdf, 0x35, 0x11, 0x44, 0xc4, 0xdc, 0x88,
];

pub static ENABLED: AtomicBool = AtomicBool::new(true);
/// SHA-256 of the exe staged as `.new`, re-checked right before the swap.
static STAGED: Mutex<Option<[u8; 32]>> = Mutex::new(None);
static CHECKING: Mutex<()> = Mutex::new(()); // the daily check and a menu check never stage at once

/// "v0.4.0" newer than "0.3.0"? Numeric, dot by dot; anything unparsable is not newer.
pub fn newer(tag: &str, current: &str) -> bool {
    let v = |s: &str| s.trim_start_matches('v').split('.').map(|p| p.parse::<u64>().ok()).collect::<Option<Vec<_>>>();
    matches!((v(tag), v(current)), (Some(a), Some(b)) if a > b)
}

/// Latest release JSON → (tag, exe URL, .sha256 URL, .sig URL). A release without a signature is never installed.
pub fn parse_release(body: &str) -> Option<(String, String, String, String)> {
    let v: Value = serde_json::from_str(body).ok()?;
    let url = |name: &str| {
        v["assets"].as_array()?.iter().find(|a| a["name"] == name)?["browser_download_url"].as_str().map(String::from)
    };
    Some((v["tag_name"].as_str()?.to_string(), url(EXE)?, url(&format!("{EXE}.sha256"))?, url(&format!("{EXE}.sig"))?))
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

pub fn sha256(data: &[u8]) -> [u8; 32] {
    use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
    let mut out = [0u8; 32];
    let _ = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) };
    out
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    (s.len() % 2 == 0).then(|| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect())?
}

/// ECDSA P-256 signature (r ‖ s, 64 bytes) over `digest`, checked with Windows' own crypto.
pub fn verify(pubkey: &[u8; 64], digest: &[u8; 32], sig: &[u8]) -> bool {
    use windows::Win32::Security::Cryptography::*;
    if sig.len() != 64 || pubkey.iter().all(|&b| b == 0) {
        return false;
    }
    let mut blob = Vec::with_capacity(72); // BCRYPT_ECCKEY_BLOB { magic "ECS1", cbKey 32 } + X + Y
    blob.extend(0x3153_4345u32.to_le_bytes());
    blob.extend(32u32.to_le_bytes());
    blob.extend(pubkey);
    unsafe {
        let mut key = BCRYPT_KEY_HANDLE::default();
        if BCryptImportKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, None, BCRYPT_ECCPUBLIC_BLOB, &mut key, &blob, 0).is_err() {
            return false;
        }
        let ok = BCryptVerifySignature(key, None, digest, sig, BCRYPT_FLAGS(0)).is_ok();
        let _ = BCryptDestroyKey(key);
        ok
    }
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

/// One check: Some(Some(tag)) when a newer, verified exe has been staged next to ours as `<exe>.new`,
/// Some(None) when this is the latest release, None when the check failed.
fn check() -> Option<Option<String>> {
    let _one = CHECKING.lock().ok()?;
    let ua = format!("User-Agent: floating-ai-usage/{}\r\nAccept: application/vnd.github+json\r\n", env!("CARGO_PKG_VERSION"));
    let (code, body, ..) = http::get_public("api.github.com", REPO, &ua, 1024 * 1024).ok()?;
    let (tag, exe_url, sha_url, sig_url) = (code == 200).then(|| parse_release(&String::from_utf8_lossy(&body))).flatten()?;
    if !newer(&tag, env!("CARGO_PKG_VERSION")) {
        return Some(None);
    }
    let want = expected_sha(&String::from_utf8_lossy(&fetch(&sha_url, 4096)?))?;
    // the release is this very exe (a tag pushed without bumping Cargo.toml): don't loop download → restart
    if std::fs::read(exe_path()?).is_ok_and(|me| hex(&sha256(&me)) == want) {
        return Some(None);
    }
    let sig = unhex(&String::from_utf8_lossy(&fetch(&sig_url, 4096)?))?;
    let exe = fetch(&exe_url, EXE_MAX)?;
    let digest = sha256(&exe);
    if !exe.starts_with(b"MZ") || hex(&digest) != want || !verify(&PUBKEY, &digest, &sig) {
        return None;
    }
    std::fs::write(exe_path()?.with_extension("exe.new"), &exe).ok()?;
    *STAGED.lock().ok()? = Some(digest);
    Some(Some(tag))
}

/// Menu "check now": runs one check off the UI thread, whether or not auto-update is on.
pub fn check_now(done: impl FnOnce(Option<Option<String>>) + Send + 'static) {
    std::thread::spawn(move || done(check()));
}

/// Background checker: a minute after start, then every 24 h. `ready` runs once an update is staged.
pub fn start(ready: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(60));
        loop {
            if ENABLED.load(Ordering::Relaxed) && check().flatten().is_some() {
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
    // only the file this process downloaded and verified: a `.new` planted next to us (or a forged message) is refused
    let staged = (*STAGED.lock().ok()?)?;
    if sha256(&std::fs::read(&new).ok()?) != staged {
        return None;
    }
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
        assert_eq!(parse_release(j), None); // no .sig → not installable
        let j = j.replace("]}", r#",{"name":"floating-ai-usage.exe.sig","browser_download_url":"https://github.com/k22pr/floating-ai-usage/releases/download/v0.4.0/floating-ai-usage.exe.sig"}]}"#);
        let (tag, exe, sha, sig) = parse_release(&j).unwrap();
        assert_eq!(tag, "v0.4.0");
        assert!(exe.ends_with("/floating-ai-usage.exe") && sha.ends_with(".sha256") && sig.ends_with(".sig"));
    }
    #[test] fn only_github_https() {
        assert_eq!(split_url("https://github.com/a/b?x=1"), Some(("github.com", "/a/b?x=1")));
        assert_eq!(split_url("https://release-assets.githubusercontent.com/x"), Some(("release-assets.githubusercontent.com", "/x")));
        assert_eq!(split_url("http://github.com/a"), None);
        assert_eq!(split_url("https://evil.example/a"), None);
        assert_eq!(split_url("https://github.com.evil.example/a"), None);
    }
    #[test] fn checksum() {
        assert_eq!(hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(unhex("0aFf\n"), Some(vec![0x0a, 0xff]));
        assert_eq!(unhex("0g"), None);
        let line = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD *floating-ai-usage.exe\n";
        assert_eq!(expected_sha(line).as_deref(), Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        assert_eq!(expected_sha("nope"), None);
    }
    /// Test-only signer: a fresh P-256 key, its public X ‖ Y, and a signature over `digest`.
    fn keypair_sign(digest: &[u8; 32]) -> ([u8; 64], Vec<u8>) {
        use windows::Win32::Security::Cryptography::*;
        unsafe {
            let mut key = BCRYPT_KEY_HANDLE::default();
            assert!(BCryptGenerateKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, &mut key, 256, 0).is_ok());
            assert!(BCryptFinalizeKeyPair(key, 0).is_ok());
            let (mut blob, mut n) = ([0u8; 72], 0u32);
            assert!(BCryptExportKey(key, None, BCRYPT_ECCPUBLIC_BLOB, Some(&mut blob), &mut n, 0).is_ok());
            let mut sig = vec![0u8; 64];
            assert!(BCryptSignHash(key, None, digest, Some(&mut sig), &mut n, BCRYPT_FLAGS(0)).is_ok());
            let _ = BCryptDestroyKey(key);
            (blob[8..].try_into().unwrap(), sig)
        }
    }
    #[test] fn signature() {
        let d = sha256(b"exe bytes");
        let (pk, sig) = keypair_sign(&d);
        assert!(verify(&pk, &d, &sig));
        assert!(!verify(&pk, &sha256(b"other exe"), &sig)); // wrong file
        let mut bad = sig.clone(); bad[10] ^= 1;
        assert!(!verify(&pk, &d, &bad));                    // tampered signature
        let (other, _) = keypair_sign(&d);
        assert!(!verify(&other, &d, &sig));                 // someone else's key
        assert!(!verify(&[0; 64], &d, &sig));               // no key configured → nothing installs
        assert!(!verify(&pk, &d, &sig[..63]));
    }
}
