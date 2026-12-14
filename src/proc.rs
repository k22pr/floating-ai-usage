use crate::model::Status;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, Read};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};
use windows::Win32::System::Registry::*;
use windows::core::{PCWSTR, w};

const LINE_MAX: u64 = 64 * 1024;
pub const OUT_MAX: u64 = 1024 * 1024;

/// First `name.exe`, then `name.cmd`, in absolute PATH entries only (spec 5.7: no PATHEXT, no cwd/app dir).
pub fn find_exe(name: &str, path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path).filter(|d| d.is_absolute()).find_map(|d| {
        ["exe", "cmd"].iter().map(|ext| d.join(format!("{name}.{ext}"))).find(|p| p.is_file())
    })
}

/// Expand `%VAR%`; unknown variables stay as written.
pub fn expand(s: &str, var: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('%') {
            Some(j) => match var(&after[..j]) {
                Some(v) => { out.push_str(&v); rest = &after[j + 1..]; }
                None => { out.push('%'); rest = after; }
            },
            None => { out.push('%'); rest = after; }
        }
    }
    out + rest
}

fn reg_path(root: HKEY, key: PCWSTR) -> Option<String> {
    unsafe {
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        let mut len = 0u32;
        RegGetValueW(root, key, w!("Path"), flags, None, None, Some(&mut len)).ok().ok()?;
        let mut buf = vec![0u16; len as usize / 2 + 1];
        RegGetValueW(root, key, w!("Path"), flags, None, Some(buf.as_mut_ptr() as _), Some(&mut len)).ok().ok()?;
        let s = String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]);
        Some(expand(&s, |k| std::env::var(k).ok()))
    }
}

/// Current PATH from the registry (system then user, like Windows builds it), so new installs show up without a restart.
pub fn registry_path() -> OsString {
    let sys = reg_path(HKEY_LOCAL_MACHINE, w!(r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment"));
    let user = reg_path(HKEY_CURRENT_USER, w!("Environment"));
    match (sys, user) {
        (None, None) => std::env::var_os("PATH").unwrap_or_default(),
        (s, u) => [s, u].into_iter().flatten().collect::<Vec<_>>().join(";").into(),
    }
}

/// A child in its own job: dropping it (or the app dying) kills the whole process tree.
pub struct Proc {
    pub child: Child,
    job: HANDLE,
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        unsafe { let _ = CloseHandle(self.job); } // KILL_ON_JOB_CLOSE takes grandchildren too
        let _ = self.child.wait();
    }
}

/// Resume the (single) thread of a process created suspended.
fn resume(pid: u32) {
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else { return };
        let mut t = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut ok = Thread32First(snap, &mut t).is_ok();
        while ok {
            if t.th32OwnerProcessID == pid {
                if let Ok(h) = OpenThread(THREAD_SUSPEND_RESUME, false, t.th32ThreadID) {
                    ResumeThread(h);
                    let _ = CloseHandle(h);
                }
            }
            ok = Thread32Next(snap, &mut t).is_ok();
        }
        let _ = CloseHandle(snap);
    }
}

/// Spawn with constant args, no console, stderr discarded (spec 5.7).
pub fn spawn(exe: &Path, args: &[&str], cwd: &Path) -> io::Result<Proc> {
    let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(io::Error::other)?;
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let set = unsafe {
        SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as _, size_of_val(&info) as u32)
    };
    let child = set.map_err(io::Error::other).and_then(|_| {
        Command::new(exe).args(args).current_dir(cwd).creation_flags(0x0800_0004) // CREATE_NO_WINDOW | CREATE_SUSPENDED
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
    });
    match child {
        Ok(child) => {
            // started suspended, so the child joins the job before it can start any grandchild (cmd → node)
            unsafe { let _ = AssignProcessToJobObject(job, HANDLE(child.as_raw_handle())); }
            resume(child.id());
            Ok(Proc { child, job })
        }
        Err(e) => { unsafe { let _ = CloseHandle(job); } Err(e) }
    }
}

/// One line, at most 64 KB.
pub fn read_line(r: &mut impl BufRead, buf: &mut String) -> io::Result<usize> {
    buf.clear();
    let n = r.take(LINE_MAX + 1).read_line(buf)?;
    if n as u64 > LINE_MAX { Err(io::Error::other("line too long")) } else { Ok(n) }
}

/// Run to completion; stdout capped at 1 MB; timeout or overflow kills the tree.
pub fn output(exe: &Path, args: &[&str], cwd: &Path, timeout: Duration) -> Result<String, Status> {
    let mut p = spawn(exe, args, cwd).map_err(|_| Status::Error)?;
    let mut out = p.child.stdout.take().ok_or(Status::Error)?;
    drop(p.child.stdin.take());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let r = (&mut out).take(OUT_MAX + 1).read_to_end(&mut buf);
        let _ = tx.send(r.map(|_| buf));
    });
    match rx.recv_timeout(timeout) {
        Ok(Ok(buf)) if buf.len() as u64 <= OUT_MAX => String::from_utf8(buf).map_err(|_| Status::Unexpected),
        _ => Err(Status::Error), // drop(p) kills the tree
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Status;
    use std::ffi::OsStr;
    use std::time::Duration;
    fn tmp(n: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("ai-usage-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    fn touch(p: &std::path::Path) { std::fs::write(p, b"").unwrap(); }
    #[test] fn find_exe_prefers_exe_then_cmd() {
        let (a, b) = (tmp("a"), tmp("b"));
        touch(&b.join("codex.cmd"));
        let path = std::env::join_paths([&a, &b]).unwrap();
        assert_eq!(find_exe("codex", &path), Some(b.join("codex.cmd")));
        touch(&a.join("codex.exe"));
        assert_eq!(find_exe("codex", &path), Some(a.join("codex.exe")));
        assert_eq!(find_exe("agy", &path), None);
    }
    #[test] fn find_exe_skips_relative_and_scripts() {
        let a = tmp("c");
        touch(&a.join("agy.js")); touch(&a.join("agy.bat"));
        assert_eq!(find_exe("agy", &std::env::join_paths([a.as_path()]).unwrap()), None); // 스크립트 확장자는 안 고름
        std::env::set_current_dir(&a).unwrap(); touch(&a.join("agy.exe"));
        assert_eq!(find_exe("agy", OsStr::new(".;;%NOPE%")), None);                     // 상대 항목은 버림
    }
    #[test] fn expand_env_vars() {
        let v = |k: &str| (k == "LOCALAPPDATA").then(|| r"C:\U\a".to_string());
        assert_eq!(expand(r"%LOCALAPPDATA%\bin;%NOPE%\x", v), r"C:\U\a\bin;%NOPE%\x");
    }
    #[test] fn long_line_rejected() { let mut s = String::new(); assert!(read_line(&mut "x".repeat(70_000).as_bytes(), &mut s).is_err()); }
    #[test] fn output_times_out() {
        let ps = find_exe("powershell", &std::env::var_os("PATH").unwrap()).unwrap();
        assert_eq!(output(&ps, &["-NoProfile", "-Command", "Start-Sleep 5"], &std::env::temp_dir(), Duration::from_millis(300)), Err(Status::Error));
    }
    #[test] fn output_runs_child_and_grandchild() {
        // cmd starts a grandchild (cmd) immediately: spawn must still resume and finish the tree
        let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
        let out = output(&cmd, &["/c", "cmd", "/c", "echo", "hi"], &std::env::temp_dir(), Duration::from_secs(5));
        assert_eq!(out.map(|s| s.trim().to_string()), Ok("hi".to_string()));
    }
}
