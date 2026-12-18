use crate::http;
use crate::model::{ProviderUsage, Status, UsageWindow, cap, iso_ms, now_ms, pct, sane_reset, wipe};
use serde_json::Value;

/// Parse `/api/oauth/usage`. Values are utilization, so remaining = 100 - utilization (spec 5.2 Claude 4).
pub fn parse(body: &str, now_ms: i64) -> Result<Vec<UsageWindow>, Status> {
    let v: Value = serde_json::from_str(body).map_err(|_| Status::Unexpected)?;
    let limit = |kind: &str| {
        v["limits"].as_array()?.iter()
            .find(|l| l["kind"] == kind)
            // 0 % with no reset is a placeholder for a limit the plan doesn't have (Ultra: no 5h limit)
            .filter(|l| !(l["percent"].as_f64() == Some(0.0) && l["resets_at"].is_null()))
            .map(|l| (l["percent"].as_f64(), &l["resets_at"]))
    };
    let mut out = Vec::new();
    for (key, kind, minutes) in [("five_hour", "session", 300), ("seven_day", "weekly_all", 10080)] {
        let w = &v[key];
        let (used, reset) = match w["utilization"].as_f64() {
            Some(u) => (Some(u), &w["resets_at"]),
            // `"five_hour": null` (Ultra has no 5h limit) → weekly only
            None => match limit(kind) {
                Some(l) => l,
                None => continue,
            },
        };
        let remaining = used.and_then(|u| pct(100.0 - u)).ok_or(Status::Unexpected)?;
        let resets_at = reset.as_str().and_then(iso_ms).and_then(|ms| sane_reset(ms, now_ms));
        out.push(UsageWindow { group: None, minutes, remaining, resets_at });
    }
    // per-model weekly caps (e.g. Fable) live only in limits[] as weekly_scoped, named by the model
    for l in v["limits"].as_array().into_iter().flatten().filter(|l| l["kind"] == "weekly_scoped") {
        let Some(name) = l["scope"]["model"]["display_name"].as_str().map(cap).filter(|n| !n.is_empty()) else { continue };
        let Some(remaining) = l["percent"].as_f64().and_then(|u| pct(100.0 - u)) else { continue };
        let resets_at = l["resets_at"].as_str().and_then(iso_ms).and_then(|ms| sane_reset(ms, now_ms));
        out.push(UsageWindow { group: Some(name), minutes: 10080, remaining, resets_at });
    }
    if out.is_empty() { Err(Status::Unexpected) } else { Ok(out) }
}

/// Read `.credentials.json` → (access token, plan). Token must be printable ASCII ≤ 512 (header injection guard).
/// Only the fields we need, borrowed from the (wiped-after) file buffer: refreshToken etc. are never copied.
#[derive(serde::Deserialize)]
struct Creds<'a> {
    #[serde(rename = "claudeAiOauth", borrow)]
    oauth: Option<Oauth<'a>>,
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Oauth<'a> {
    access_token: Option<&'a str>,
    expires_at: Option<i64>,
    subscription_type: Option<&'a str>,
}

pub fn read_creds(json: &str, now_ms: i64) -> Result<(String, Option<String>), Status> {
    let c: Creds = serde_json::from_str(json).map_err(|_| Status::Unexpected)?;
    let o = c.oauth.ok_or(Status::NotLoggedIn)?;
    let token = o.access_token.ok_or(Status::NotLoggedIn)?;
    if token.is_empty() || token.len() > 512 || !token.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(Status::Unexpected);
    }
    if o.expires_at.is_some_and(|e| e <= now_ms) {
        return Err(Status::TokenExpired);
    }
    Ok((token.to_string(), o.subscription_type.map(cap).filter(|s| !s.is_empty())))
}

/// `claude --version` output → User-Agent; anything odd falls back to `claude-code/2`.
pub fn user_agent(version_output: &str) -> String {
    let t = version_output.trim();
    let ok = |v: &&str| !t.chars().any(char::is_control) && v.len() <= 32
        && v.bytes().all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b));
    format!("claude-code/{}", t.split_whitespace().next().filter(ok).unwrap_or("2"))
}

fn creds_path() -> Option<std::path::PathBuf> {
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(Into::into)
        .or_else(|| std::env::var_os("USERPROFILE").map(|h| std::path::PathBuf::from(h).join(".claude")))?;
    Some(dir.join(".credentials.json"))
}

/// Expiry (ms) of the stored token; the token itself is never copied.
pub fn expires_at() -> Option<i64> {
    let mut raw = read_file(&creds_path()?).ok()?;
    let e = std::str::from_utf8(&raw).ok().and_then(|s| serde_json::from_str::<Creds>(s).ok()).and_then(|c| c.oauth?.expires_at);
    wipe(&mut raw);
    e
}

/// Expired or within 30 min of it (more than one 15-min fetch interval): time to let the CLI renew it.
pub fn needs_renew(expires_at: Option<i64>, now_ms: i64) -> bool {
    expires_at.is_some_and(|e| e - now_ms < 30 * 60_000)
}

/// True when a credentials file exists (used to decide "installed" together with the exe).
pub fn has_creds() -> bool {
    creds_path().is_some_and(|p| p.is_file())
}

/// Size-checked read: missing → NotLoggedIn, over 1 MB → Unexpected, other failures (locked mid-write) → Error.
fn read_file(p: &std::path::Path) -> Result<Vec<u8>, Status> {
    let m = std::fs::metadata(p).map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { Status::NotLoggedIn } else { Status::Error })?;
    if m.len() > 1024 * 1024 {
        return Err(Status::Unexpected);
    }
    std::fs::read(p).map_err(|_| Status::Error)
}

/// `/api/oauth/profile` → `organization.plan_display_name` ("Ultra"); the rest (email, names) is never kept.
pub fn parse_plan(body: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Profile { organization: Option<Org> }
    #[derive(serde::Deserialize)]
    struct Org { plan_display_name: Option<String> }
    let p: Profile = serde_json::from_str(body).ok()?;
    p.organization?.plan_display_name.map(|s| crate::model::clean(&s)).filter(|s| !s.is_empty())
}

/// One usage fetch, plus the profile's plan name when `want_plan`. Returns (usage, `Some(Retry-After)` on 429 —
/// the caller backs off, profile plan). Token never leaves this function.
pub fn fetch(ua: &str, want_plan: bool) -> (ProviderUsage, Option<Option<u64>>, Option<String>) {
    let mut u = ProviderUsage::new("claude", Status::Ok);
    let mut raw = match creds_path().ok_or(Status::NotLoggedIn).and_then(|p| read_file(&p)) {
        Ok(b) => b,
        Err(s) => { u.status = s; return (u, None, None); }
    };
    let creds = std::str::from_utf8(&raw).map_err(|_| Status::Unexpected).and_then(|s| read_creds(s, now_ms()));
    wipe(&mut raw);
    let (mut token, plan) = match creds {
        Ok(c) => c,
        Err(s) => { u.status = s; return (u, None, None); }
    };
    u.plan = plan;
    // sized up front so no partially-filled copy of the token is freed unwiped; http::get wipes each copy
    let headers = || {
        let mut h = String::with_capacity(token.len() + ua.len() + 96);
        for s in ["Authorization: Bearer ", &token, "\r\nanthropic-beta: oauth-2025-04-20\r\nUser-Agent: ", ua, "\r\n"] {
            h.push_str(s);
        }
        h
    };
    let res = http::get("api.anthropic.com", "/api/oauth/usage", &mut headers());
    let profile = match &res {
        Ok((200..=299, ..)) if want_plan => match http::get("api.anthropic.com", "/api/oauth/profile", &mut headers()) {
            Ok((200..=299, body, _)) => std::str::from_utf8(&body).ok().and_then(parse_plan),
            _ => None,
        },
        _ => None,
    };
    wipe(unsafe { token.as_bytes_mut() });
    let mut limited = None;
    u.status = match res {
        Ok((200..=299, body, _)) => match std::str::from_utf8(&body).map_err(|_| Status::Unexpected).and_then(|b| parse(b, now_ms())) {
            Ok(w) => { u.windows = w; u.fetched_at = Some(now_ms()); Status::Ok }
            Err(s) => s,
        },
        Ok((401, ..)) => Status::TokenExpired,
        Ok((429, _, ra)) => { limited = Some(ra); Status::Error }
        _ => Status::Error, // 3xx (no redirects), 407, 5xx, network
    };
    (u, limited, profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Status;
    const NOW: i64 = 1_797_206_400_000; // 2026-12-14T00:00Z
    #[test] fn legacy_buckets() {
        let w = parse(r#"{"five_hour":{"utilization":28.0,"resets_at":"2026-12-14T08:00:00Z"},"seven_day":{"utilization":41,"resets_at":"2026-12-17T08:00:00Z"}}"#, NOW).unwrap();
        assert_eq!((w[0].minutes, w[0].remaining), (300, 72.0));
        assert_eq!((w[1].minutes, w[1].remaining), (10080, 59.0));
        assert_eq!(w[0].resets_at, Some(1_797_235_200_000));
    }
    #[test] fn limits_fallback_and_placeholder() {
        let w = parse(r#"{"five_hour":null,"limits":[{"kind":"session","percent":0,"resets_at":null},{"kind":"weekly_all","percent":90,"resets_at":"2026-12-17T08:00:00Z"}]}"#, NOW).unwrap();
        // a 0 % session with no reset is a placeholder (Ultra has no 5h limit): weekly only
        assert_eq!(w.iter().map(|w| (w.minutes, w.remaining, w.resets_at.is_some())).collect::<Vec<_>>(), [(10080, 10.0, true)]);
        // a real session entry still counts
        let w = parse(r#"{"five_hour":null,"limits":[{"kind":"session","percent":30,"resets_at":"2026-12-14T08:00:00Z"}]}"#, NOW).unwrap();
        assert_eq!((w[0].minutes, w[0].remaining), (300, 70.0));
    }
    #[test] fn no_five_hour_limit_is_weekly_only() {
        let w = parse(r#"{"five_hour":null,"seven_day":{"utilization":10,"resets_at":"2026-12-17T08:00:00Z"}}"#, NOW).unwrap();
        assert_eq!(w.iter().map(|w| (w.minutes, w.remaining, w.resets_at.is_some())).collect::<Vec<_>>(), [(10080, 90.0, true)]);
        assert_eq!(parse(r#"{"seven_day":{"utilization":10}}"#, NOW).unwrap().len(), 1); // no five_hour key: nothing invented
    }
    #[test] fn weekly_scoped_model_limits() {
        // shape seen on current accounts: the per-model weekly cap (Fable) exists only in limits[]
        let w = parse(r#"{"five_hour":{"utilization":9,"resets_at":"2026-12-14T08:00:00Z"},"seven_day":{"utilization":7,"resets_at":"2026-12-17T08:00:00Z"},
            "limits":[{"kind":"weekly_all","percent":7,"resets_at":"2026-12-17T08:00:00Z","scope":null},
                      {"kind":"weekly_scoped","percent":12,"resets_at":"2026-12-17T08:00:00Z","scope":{"model":{"id":null,"display_name":"Fable"}}},
                      {"kind":"weekly_scoped","percent":3,"resets_at":null,"scope":{"model":{"display_name":"Opus\u202e"}}},
                      {"kind":"weekly_scoped","percent":50,"scope":null}]}"#, NOW).unwrap();
        assert_eq!(w.len(), 4);
        assert_eq!((w[2].group.as_deref(), w[2].minutes, w[2].remaining), (Some("Fable"), 10080, 88.0));
        assert!(w[2].resets_at.is_some());
        assert_eq!((w[3].group.as_deref(), w[3].remaining, w[3].resets_at), (Some("Opus"), 97.0, None)); // not started; control chars cleaned
    }
    #[test] fn garbage_is_unexpected() { assert_eq!(parse("{}", NOW), Err(Status::Unexpected)); assert_eq!(parse("<html>", NOW), Err(Status::Unexpected)); }
    #[test] fn out_of_range_clamped() { assert_eq!(parse(r#"{"five_hour":{"utilization":130}}"#, NOW).unwrap()[0].remaining, 0.0); }
    #[test] fn creds_expired() { assert_eq!(read_creds(r#"{"claudeAiOauth":{"accessToken":"t","expiresAt":1000}}"#, 2000), Err(Status::TokenExpired)); }
    #[test] fn creds_ok_plan() { assert_eq!(read_creds(r#"{"claudeAiOauth":{"accessToken":"t","expiresAt":3000,"subscriptionType":"max"}}"#, 2000), Ok(("t".into(), Some("Max".into())))); }
    #[test] fn renew_when_expired_or_close() {
        assert!(needs_renew(Some(NOW - 1), NOW));                // expired
        assert!(needs_renew(Some(NOW + 29 * 60_000), NOW));      // within 30 min
        assert!(!needs_renew(Some(NOW + 31 * 60_000), NOW));     // still fine
        assert!(!needs_renew(None, NOW));                        // no expiry recorded: leave it
    }
    #[test] fn creds_missing_token() { assert_eq!(read_creds("{}", 0), Err(Status::NotLoggedIn)); }
    #[test] fn creds_rejects_header_injection() { assert_eq!(read_creds(r#"{"claudeAiOauth":{"accessToken":"t\r\nX-Evil: 1","expiresAt":3000}}"#, 2000), Err(Status::Unexpected)); }
    #[test] fn user_agent_sanitized() {
        assert_eq!(user_agent("2.1.346 (Claude Code)\n"), "claude-code/2.1.346");
        assert_eq!(user_agent("2.1\r\nX-Evil: 1"), "claude-code/2");
        assert_eq!(user_agent(""), "claude-code/2");
    }
    #[test] fn creds_file_errors() {
        let d = std::env::temp_dir().join("ai-usage-creds-test");
        let _ = std::fs::create_dir_all(&d);
        assert_eq!(read_file(&d.join("missing.json")).err(), Some(Status::NotLoggedIn));
        let big = d.join("big.json");
        std::fs::write(&big, vec![b' '; 1024 * 1024 + 1]).unwrap();
        assert_eq!(read_file(&big).err(), Some(Status::Unexpected));
        assert_eq!(read_file(&d).err(), Some(Status::Error)); // unreadable (a folder, or locked mid-write)
    }
    #[test] fn plan_from_profile() {
        let body = r#"{"account":{"email":"a@b.c","has_claude_max":true},
            "organization":{"organization_type":"claude_max","plan_display_name":"Ultra","name":"x"}}"#;
        assert_eq!(parse_plan(body), Some("Ultra".to_string()));
        assert_eq!(parse_plan(r#"{"organization":{"plan_display_name":"Max\u202e"}}"#), Some("Max".to_string())); // cleaned
        assert_eq!(parse_plan(r#"{"organization":{"plan_display_name":""}}"#), None);
        assert_eq!(parse_plan("{}"), None);
    }
}
