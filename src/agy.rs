use crate::model::{ProviderUsage, Status, UsageWindow, clean, iso_ms, now_ms, pct, sane_reset};
use crate::proc;
use std::path::Path;
use std::time::Duration;
use serde_json::Value;

/// `agy usage --json` stdout → windows, group order kept, 5h before weekly (spec 5.2 agy 3–6).
pub fn parse(stdout: &str, now_ms: i64) -> Result<Vec<UsageWindow>, Status> {
    let v: Value = serde_json::from_str(stdout).map_err(|_| Status::Unexpected)?;
    if v["status"] != "SUCCESS" {
        return Err(Status::Error);
    }
    let groups = v.pointer("/command/data/groups").and_then(Value::as_array).ok_or(Status::Unexpected)?;
    let mut out = Vec::new();
    for g in groups {
        let name = match g["name"].as_str().unwrap_or("") {
            "Gemini Models" => "Gemini".to_string(),
            "Claude and GPT models" => "외부 모델".to_string(),
            n => clean(n),
        };
        let mut ws: Vec<UsageWindow> = g["buckets"].as_array().into_iter().flatten().filter_map(|b| {
            let minutes = match b["window"].as_str()? { "5h" => 300, "weekly" => 10080, _ => return None };
            let remaining = pct(b["remaining_fraction"].as_f64()? * 100.0)?;
            let resets_at = b["reset_time"].as_str().and_then(iso_ms).and_then(|ms| sane_reset(ms, now_ms));
            Some(UsageWindow { group: Some(name.clone()), minutes, remaining, resets_at })
        }).collect();
        ws.sort_by_key(|w| w.minutes);
        out.extend(ws);
    }
    if out.is_empty() { Err(Status::Unexpected) } else { Ok(out) }
}

/// `agy usage --json`, 30 s limit.
pub fn fetch(exe: Option<&Path>, cwd: &Path) -> ProviderUsage {
    let mut u = ProviderUsage::new("agy", Status::Ok);
    let Some(exe) = exe else { u.status = Status::NotInstalled; return u };
    u.status = match proc::output(exe, &["usage", "--json"], cwd, Duration::from_secs(30)).and_then(|o| parse(&o, now_ms())) {
        Ok(w) => { u.windows = w; u.fetched_at = Some(now_ms()); Status::Ok }
        Err(s) => s,
    };
    u
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Status;
    const NOW: i64 = 1_797_206_400_000;
    const SAMPLE: &str = r#"{ "status": "SUCCESS",
     "command": { "name": "usage", "data": { "groups": [
       { "name": "Gemini Models", "buckets": [
         { "id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.969, "reset_time": "2026-12-20T08:55:39Z" },
         { "id": "gemini-5h", "window": "5h", "remaining_fraction": 1, "reset_time": "2026-12-14T08:44:15Z" } ] },
       { "name": "Claude and GPT models", "buckets": [
         { "id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.251, "reset_time": "2026-12-18T03:46:42Z" },
         { "id": "3p-5h", "window": "5h", "remaining_fraction": 1 } ] } ] } } }"#;
    #[test] fn groups_and_windows() {
        let got: Vec<_> = parse(SAMPLE, NOW).unwrap().iter().map(|w| (w.group.clone().unwrap(), w.minutes, w.remaining.round() as i32, w.resets_at.is_some())).collect();
        assert_eq!(got, vec![("Gemini".into(),300,100,true),("Gemini".into(),10080,97,true),("외부 모델".into(),300,100,false),("외부 모델".into(),10080,25,true)]);
    }
    #[test] fn agy_unknown_window_skipped() {
        let w = parse(r#"{"status":"SUCCESS","command":{"data":{"groups":[{"name":"New Pool","buckets":[{"window":"daily","remaining_fraction":0.5},{"window":"5h","remaining_fraction":0.5}]}]}}}"#, NOW).unwrap();
        assert_eq!(w.len(), 1); assert_eq!(w[0].group.as_deref(), Some("New Pool"));
    }
    #[test] fn agy_failure_status() { assert_eq!(parse(r#"{"status":"ERROR"}"#, NOW), Err(Status::Error)); assert_eq!(parse("not json", NOW), Err(Status::Unexpected)); }
}
