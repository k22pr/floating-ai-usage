//! Release signing, run on the maintainer's PC only. The private key never goes to GitHub.
//!   cargo run --example sign -- keygen        new key (DPAPI-protected file), prints the public key for src/update.rs
//!   cargo run --example sign -- sign v0.5.0   downloads that release's exe, checks its .sha256, uploads the .sig
//!   cargo run --example sign -- export        prints the private key once, to keep in a password manager
//!   cargo run --example sign -- import        reads that text from stdin and writes a new key file (new PC / reinstall)
//! The key file is %USERPROFILE%\.floating-ai-usage\release-signing.key, or wherever FLOATING_AI_USAGE_KEY points.
use std::path::PathBuf;
use std::process::Command;
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::*;

const REPO: &str = "k22pr/floating-ai-usage";
const EXE: &str = "floating-ai-usage.exe";

fn key_path() -> PathBuf {
    std::env::var_os("FLOATING_AI_USAGE_KEY").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("USERPROFILE").expect("USERPROFILE")).join(".floating-ai-usage").join("release-signing.key")
    })
}

/// DPAPI: only this Windows user on this PC can read the key file back.
fn dpapi(data: &[u8], protect: bool) -> Vec<u8> {
    unsafe {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as _ };
        let mut out = CRYPT_INTEGER_BLOB::default();
        let ok = if protect {
            CryptProtectData(&input, windows::core::w!("floating-ai-usage release key"), None, None, None, 0, &mut out)
        } else {
            CryptUnprotectData(&input, None, None, None, None, 0, &mut out)
        };
        ok.expect("DPAPI");
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
        v
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let _ = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) };
    out
}

fn keygen() {
    let path = key_path();
    assert!(!path.exists(), "{} already exists; delete it yourself if you really want a new key", path.display());
    unsafe {
        let mut key = BCRYPT_KEY_HANDLE::default();
        BCryptGenerateKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, &mut key, 256, 0).ok().expect("generate");
        BCryptFinalizeKeyPair(key, 0).ok().expect("finalize");
        let (mut private, mut public, mut n) = ([0u8; 104], [0u8; 72], 0u32);
        BCryptExportKey(key, None, BCRYPT_ECCPRIVATE_BLOB, Some(&mut private), &mut n, 0).ok().expect("export");
        BCryptExportKey(key, None, BCRYPT_ECCPUBLIC_BLOB, Some(&mut public), &mut n, 0).ok().expect("export");
        let _ = BCryptDestroyKey(key);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, dpapi(&private, true)).unwrap();
        private.fill(0);
        let bytes: Vec<String> = public[8..].iter().map(|b| format!("0x{b:02x}")).collect();
        println!("key saved to {}\n\nconst PUBKEY: [u8; 64] = [{}];", path.display(), bytes.join(", "));
    }
}

/// DPAPI only works on this Windows install, so this text is the real backup. Anyone holding it can sign updates.
fn export() {
    let mut private = dpapi(&std::fs::read(key_path()).expect("no key file"), false);
    assert_eq!(private.len(), 104, "unexpected key blob");
    println!("{}", hex(&private));
    private.fill(0);
}

fn import() {
    let path = key_path();
    assert!(!path.exists(), "{} already exists; move it away first", path.display());
    let mut text = String::new();
    std::io::stdin().read_line(&mut text).unwrap();
    let t = text.trim();
    let mut private: Vec<u8> = (0..t.len()).step_by(2).filter_map(|i| u8::from_str_radix(t.get(i..i + 2)?, 16).ok()).collect();
    text.clear();
    // must be a P-256 private blob ("ECS2", 32-byte key) that Windows accepts
    let ok = private.len() == 104 && private.starts_with(&[0x45, 0x43, 0x53, 0x32, 32, 0, 0, 0]) && unsafe {
        let mut key = BCRYPT_KEY_HANDLE::default();
        let r = BCryptImportKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, None, BCRYPT_ECCPRIVATE_BLOB, &mut key, &private, 0).is_ok();
        if r { let _ = BCryptDestroyKey(key); }
        r
    };
    assert!(ok, "not an exported key");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, dpapi(&private, true)).unwrap();
    private.fill(0);
    println!("key saved to {}", path.display());
}

fn sign(tag: &str) {
    let dir = std::env::temp_dir().join(format!("floating-ai-usage-sign-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let gh = |args: &[&str]| assert!(Command::new("gh").args(args).status().is_ok_and(|s| s.success()), "gh {args:?} failed");
    let d = dir.to_str().unwrap();
    gh(&["release", "download", tag, "--repo", REPO, "--dir", d, "-p", EXE, "-p", &format!("{EXE}.sha256")]);
    let exe = std::fs::read(dir.join(EXE)).unwrap();
    let digest = sha256(&exe);
    let listed = std::fs::read_to_string(dir.join(format!("{EXE}.sha256"))).unwrap();
    assert!(listed.to_ascii_lowercase().starts_with(&hex(&digest)), "exe doesn't match its .sha256");
    let mut private = dpapi(&std::fs::read(key_path()).expect("no key: run keygen first"), false);
    let sig = unsafe {
        let mut key = BCRYPT_KEY_HANDLE::default();
        BCryptImportKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, None, BCRYPT_ECCPRIVATE_BLOB, &mut key, &private, 0).ok().expect("import");
        let (mut sig, mut n) = ([0u8; 64], 0u32);
        BCryptSignHash(key, None, &digest, Some(&mut sig), &mut n, BCRYPT_FLAGS(0)).ok().expect("sign");
        let _ = BCryptDestroyKey(key);
        sig
    };
    private.fill(0);
    let sig_path = dir.join(format!("{EXE}.sig"));
    std::fs::write(&sig_path, hex(&sig)).unwrap();
    gh(&["release", "upload", tag, "--repo", REPO, "--clobber", sig_path.to_str().unwrap()]);
    println!("signed {tag}: sha256 {}", hex(&digest));
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["keygen"] => keygen(),
        ["sign", tag] => sign(tag),
        ["export"] => export(),
        ["import"] => import(),
        _ => eprintln!("usage: sign keygen | export | import | sign <tag>"),
    }
}
