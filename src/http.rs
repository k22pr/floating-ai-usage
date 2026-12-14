use crate::model::{Status, wipe};
use std::ffi::c_void;
use windows::Win32::Networking::WinHttp::*;
use windows::core::{HSTRING, PCWSTR, w};

const BODY_MAX: usize = 1024 * 1024;

/// A response: status, body, Retry-After seconds (when sent as a number), Location (on redirects).
pub type Resp = (u16, Vec<u8>, Option<u64>, Option<String>);

/// Closes a WinHTTP handle on drop.
struct H(*mut c_void);
impl Drop for H {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { let _ = WinHttpCloseHandle(self.0); }
        }
    }
}

fn opt(h: &H, option: u32, v: u32) -> windows::core::Result<()> {
    unsafe { WinHttpSetOption(Some(h.0), option, Some(&v.to_ne_bytes())) }
}

/// HTTPS GET with spec 5.7 rules. `headers` ("Name: v\r\n"…) is wiped afterwards.
/// Returns (status, body, Retry-After seconds when sent as a number).
pub fn get(host: &str, path: &str, headers: &mut String) -> Result<(u16, Vec<u8>, Option<u64>), Status> {
    let mut wide: Vec<u16> = Vec::with_capacity(headers.len()); // exact for ASCII headers: no realloc copies
    wide.extend(headers.encode_utf16());
    let r = request(host, path, &wide, BODY_MAX).map(|(c, b, ra, _)| (c, b, ra));
    wipe(&mut wide);
    wipe(unsafe { headers.as_bytes_mut() });
    headers.clear();
    r.map_err(|_| Status::Error)
}

/// Same rules, no secrets in the headers (the updater): bigger body cap, and redirects are returned, not followed.
pub fn get_public(host: &str, path: &str, headers: &str, max: usize) -> windows::core::Result<Resp> {
    request(host, path, &headers.encode_utf16().collect::<Vec<_>>(), max)
}

fn request(host: &str, path: &str, headers: &[u16], max: usize) -> windows::core::Result<Resp> {
    unsafe {
        let fail = || windows::core::Error::from_thread();
        // No agent string: the caller's headers carry User-Agent.
        let s = H(WinHttpOpen(PCWSTR::null(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if s.0.is_null() { return Err(fail()); }
        let tls = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3;
        if opt(&s, WINHTTP_OPTION_SECURE_PROTOCOLS, tls).is_err() {
            opt(&s, WINHTTP_OPTION_SECURE_PROTOCOLS, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2)?; // OS without TLS 1.3 in WinHTTP
        }
        WinHttpSetTimeouts(s.0, 15_000, 15_000, 15_000, 15_000)?;
        let c = H(WinHttpConnect(s.0, &HSTRING::from(host), INTERNET_DEFAULT_HTTPS_PORT, 0));
        if c.0.is_null() { return Err(fail()); }
        let r = H(WinHttpOpenRequest(c.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if r.0.is_null() { return Err(fail()); }
        opt(&r, WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER)?;
        opt(&r, WINHTTP_OPTION_AUTOLOGON_POLICY, WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH)?; // never send Windows credentials to a (WPAD) proxy
        WinHttpSendRequest(r.0, Some(headers), None, 0, 0, 0)?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut())?;
        let (mut code, mut len) = (0u32, 4u32);
        WinHttpQueryHeaders(r.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(),
            Some(&mut code as *mut u32 as _), &mut len, std::ptr::null_mut())?;
        let (mut ra, mut len) = (0u32, 4u32); // an HTTP-date Retry-After fails the number query → None
        let retry_after = WinHttpQueryHeaders(r.0, WINHTTP_QUERY_RETRY_AFTER | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(),
            Some(&mut ra as *mut u32 as _), &mut len, std::ptr::null_mut()).ok().map(|_| u64::from(ra));
        let mut loc = [0u16; 2048];
        let mut len = (loc.len() * 2) as u32;
        let location = WinHttpQueryHeaders(r.0, WINHTTP_QUERY_LOCATION, PCWSTR::null(), Some(loc.as_mut_ptr() as _), &mut len, std::ptr::null_mut())
            .ok().map(|_| String::from_utf16_lossy(&loc[..len as usize / 2]));
        let mut body = Vec::new();
        let mut chunk = [0u8; 16 * 1024];
        loop {
            let mut n = 0u32;
            WinHttpReadData(r.0, chunk.as_mut_ptr() as _, chunk.len() as u32, &mut n)?;
            if n == 0 { break; }
            body.extend_from_slice(&chunk[..n as usize]);
            if body.len() > max { return Err(windows::core::Error::empty()); }
        }
        Ok((code as u16, body, retry_after, location))
    }
}
