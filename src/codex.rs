use crate::model::{ProviderUsage, Status, UsageWindow, cap, now_ms, pct, sane_reset};
use crate::proc;
use serde_json::Value;
use std::io::{BufReader, Read, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

/// `account/rateLimits/read` result → windows sorted by length, plan (spec 5.2 Codex 4–5).
pub fn parse(result: &Value, now_ms: i64) -> Result<(Vec<UsageWindow>, Option<String>), Status> {
    let r = result.pointer("/rateLimitsByLimitId/codex").filter(|v| v.is_object()).unwrap_or(&result["rateLimits"]);
    let mut out = Vec::new();
    for w in [&r["primary"], &r["secondary"]] {
        let minutes = w["windowDurationMins"].as_u64().and_then(|m| u32::try_from(m).ok()).unwrap_or(0);
        let Some(used) = w["usedPercent"].as_f64() else { continue };
        if minutes == 0 {
            continue;
        }
        let remaining = pct(100.0 - used).ok_or(Status::Unexpected)?;
        let resets_at = w["resetsAt"].as_i64().and_then(|s| sane_reset(s.saturating_mul(1000), now_ms));
        out.push(UsageWindow { group: None, minutes, remaining, resets_at });
    }
    if out.is_empty() {
        return Err(Status::NotLoggedIn);
    }
    out.sort_by_key(|w| w.minutes);
    Ok((out, r["planType"].as_str().map(cap).filter(|s| !s.is_empty())))
}

/// `codex app-server` JSON-RPC: initialize → initialized → account/rateLimits/read (spec 5.2 Codex).
pub fn fetch(exe: Option<&Path>, cwd: &Path) -> ProviderUsage {
    let mut u = ProviderUsage::new("codex", Status::Ok);
    let Some(exe) = exe else { u.status = Status::NotInstalled; return u };
    let Ok(mut p) = proc::spawn(exe, &["-s", "read-only", "-a", "never", "app-server"], cwd) else {
        u.status = Status::Error;
        return u;
    };
    let (Some(mut stdin), Some(stdout)) = (p.child.stdin.take(), p.child.stdout.take()) else {
        u.status = Status::Error;
        return u;
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut r = BufReader::new(stdout.take(proc::OUT_MAX)); // spec 5.7: 1 MB total, then EOF → Error
        let mut line = String::new();
        let mut call = |msg: &str, id: i64| -> Option<Value> {
            writeln!(stdin, "{msg}").ok()?;
            loop {
                if proc::read_line(&mut r, &mut line).ok()? == 0 { return None; }
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                if v.get("method").is_some() && v.get("id").is_some() { return None; } // server request: never answer
                if v["id"] == id { return v.get("result").cloned(); }
            }
        };
        let init = format!(r#"{{"id":1,"method":"initialize","params":{{"clientInfo":{{"name":"ai-usage","version":"{}"}}}}}}"#, env!("CARGO_PKG_VERSION"));
        let res = call(&init, 1)
            .and_then(|_| call("{\"method\":\"initialized\"}\n{\"id\":2,\"method\":\"account/rateLimits/read\"}", 2));
        let _ = tx.send(res);
    });
    u.status = match rx.recv_timeout(Duration::from_secs(15)) {
        Ok(Some(result)) => match parse(&result, now_ms()) {
            Ok((w, plan)) => { u.windows = w; u.plan = plan; u.fetched_at = Some(now_ms()); Status::Ok }
            Err(s) => s,
        },
        _ => Status::Error,
    };
    drop(p); // kills the app-server tree
    u
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Status;
    use serde_json::json;
    const NOW: i64 = 1_797_206_400_000;
    #[test] fn by_limit_id_and_duration() {
        let v = json!({"rateLimitsByLimitId":{"codex":{"planType":"plus",
            "primary":{"usedPercent":91,"windowDurationMins":10080,"resetsAt":1797235200},
            "secondary":{"usedPercent":37,"windowDurationMins":300,"resetsAt":1797235200}}}});
        let (w, plan) = parse(&v, NOW).unwrap();
        assert_eq!(plan.as_deref(), Some("Plus"));
        assert_eq!((w[0].minutes, w[0].remaining), (300, 63.0)); // 분 오름차순
        assert_eq!((w[1].minutes, w[1].remaining), (10080, 9.0));
        assert_eq!(w[0].resets_at, Some(1_797_235_200_000));
    }
    #[test] fn falls_back_to_rate_limits() { assert_eq!(parse(&json!({"rateLimits":{"primary":{"usedPercent":120,"windowDurationMins":300}}}), NOW).unwrap().0[0].remaining, 0.0); }
    #[test] fn no_windows_is_not_logged_in() { assert_eq!(parse(&json!({"rateLimits":{}}), NOW).unwrap_err(), Status::NotLoggedIn); }
    #[test] fn zero_minutes_and_absurd_reset() {
        let v = json!({"rateLimits":{"primary":{"usedPercent":10,"windowDurationMins":0},"secondary":{"usedPercent":10,"windowDurationMins":300,"resetsAt":9_000_000_000_000_000i64}}});
        let (w, _) = parse(&v, NOW).unwrap();
        assert_eq!((w.len(), w[0].minutes, w[0].resets_at), (1, 300, None));
    }
}
