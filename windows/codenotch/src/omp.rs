//! omp (Oh My Pi) as a source: its accounts' limits, and whether a session is working.
//!
//! Limits come from `omp usage --json`, so omp's own credentials are never read here. Where omp has
//! an account for a provider with a ring, that account is the reading: it is the one being spent,
//! and it can differ from the login `gh` or OpenCode holds.
//!
//! Activity comes from `~/.omp/codenotch/<pid>.json`, written by `windows/omp/codenotch.ts` while a
//! session is busy or waiting and rewritten every few seconds. A file left behind by a killed
//! process stops being rewritten and is ignored.

use crate::activity::Activity;
use crate::usage::{calendar_month_duration_ms, LimitWindow, UsageSnapshot};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// (omp provider id, ring id)
const RINGS: &[(&str, &str)] = &[("github-copilot", "copilot"), ("opencode-go", "opencode")];
/// The Copilot and OpenCode pollers share one run of the CLI
const TTL: Duration = Duration::from_secs(60);
const RUN_TIMEOUT: Duration = Duration::from_secs(30);
const READING_STALE_MS: u64 = 30 * 60 * 1000;
/// The extension rewrites its file every 5 s
const HEARTBEAT_STALE: Duration = Duration::from_secs(20);

type Readings = Vec<(&'static str, UsageSnapshot)>;
static CACHE: Mutex<Option<(Instant, Readings)>> = Mutex::new(None);

fn ring_of(provider: &str) -> Option<&'static str> {
    RINGS.iter().find(|(p, _)| *p == provider).map(|(_, ring)| *ring)
}

/// PATH first, then the usual install directories: a compositor's autostart often lacks them.
pub fn find_executable() -> Option<PathBuf> {
    let name = format!("omp{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let home = dirs::home_dir();
    std::env::split_paths(&path)
        .chain(home.iter().flat_map(|h| [h.join(".local/bin"), h.join(".bun/bin")]))
        .map(|d| d.join(&name))
        .find(|p| p.is_file())
}

fn run() -> Option<Value> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(find_executable()?);
    cmd.args(["usage", "--json", "--no-extensions"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(home) = dirs::home_dir() {
        cmd.current_dir(home);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + RUN_TIMEOUT;
    let ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let out = reader.join().ok()?;
    if ok { serde_json::from_str(&out).ok() } else { None }
}

/// One reading per ring omp has an account for. Further accounts of one provider are only counted.
fn parse(v: &Value) -> Readings {
    let mut out: Readings = Vec::new();
    let mut extra: Vec<&'static str> = Vec::new();
    for report in v["reports"].as_array().into_iter().flatten() {
        let Some(ring) = report["provider"].as_str().and_then(ring_of) else { continue };
        if out.iter().any(|(r, _)| *r == ring) {
            extra.push(ring);
            continue;
        }
        let windows: Vec<LimitWindow> = report["limits"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|limit| {
                let used = limit["amount"]["usedFraction"].as_f64()?;
                // The ids each ring's headline and weekly ring are chosen by
                let id = match limit["id"].as_str()? {
                    "copilot:premium" => "premium_interactions",
                    "rolling-5h" => "rolling",
                    other => other,
                };
                let resets_at = limit["window"]["resetsAt"].as_u64();
                let duration_ms = limit["window"]["durationMs"].as_u64().or_else(|| {
                    (limit["window"]["id"] == "monthly").then(|| calendar_month_duration_ms(resets_at))?
                });
                Some(LimitWindow {
                    id: id.into(),
                    label: limit["label"].as_str().unwrap_or(id).into(),
                    used: used.clamp(0.0, 1.0),
                    resets_at,
                    duration_ms,
                    ..Default::default()
                })
            })
            .collect();
        if windows.is_empty() {
            continue;
        }
        let meta = &report["metadata"];
        let note = [meta["accountId"].as_str(), meta["plan"].as_str().or(meta["planType"].as_str()), Some("via omp")]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        out.push((ring, UsageSnapshot {
            status: "ok".into(),
            windows,
            fetched_at: report["fetchedAt"].as_u64().unwrap_or(0),
            note,
            ..Default::default()
        }));
    }
    for (ring, snap) in &mut out {
        let more = extra.iter().filter(|r| *r == ring).count();
        if more > 0 {
            snap.note.push_str(&format!(" · {more} more account(s) not shown"));
        }
    }
    out
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// omp's reading for a ring, or None when omp is not installed or has no account for it.
/// A failed run keeps the last good readings, so a ring never flips to another account on a hiccup.
pub fn reading(ring: &str) -> Option<UsageSnapshot> {
    let mut cache = crate::lock_or_recover(&CACHE);
    if cache.as_ref().is_none_or(|(at, _)| at.elapsed() >= TTL) {
        let readings = match run() {
            Some(v) => parse(&v),
            None => cache.take().map(|(_, r)| r).unwrap_or_default(),
        };
        *cache = Some((Instant::now(), readings));
    }
    let mut snap = cache.as_ref()?.1.iter().find(|(r, _)| *r == ring)?.1.clone();
    if now_ms().saturating_sub(snap.fetched_at) > READING_STALE_MS {
        snap.status = "stale".into();
    }
    Some(snap)
}

fn activity_of(v: &Value) -> Option<Activity> {
    let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    Some(Activity {
        provider: ring_of(v["provider"].as_str()?)?.into(),
        state: text("state"),
        name: text("name"),
        detail: text("detail"),
        since: v["since"].as_u64().unwrap_or(0),
    })
}

fn activity_in(dir: &std::path::Path) -> Vec<Activity> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<Activity> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter(|e| {
            let age = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
            age.is_none_or(|age| age < HEARTBEAT_STALE)
        })
        .filter_map(|e| activity_of(&serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok()?))
        .collect();
    out.sort_by(|a, b| a.since.cmp(&b.since).then_with(|| a.name.cmp(&b.name)));
    out
}

/// The sessions working or waiting on you right now
pub fn activity() -> Vec<Activity> {
    dirs::home_dir().map(|h| activity_in(&h.join(".omp/codenotch"))).unwrap_or_default()
}

/// For doctor: contains no secret values
pub fn probe() -> String {
    let Some(exe) = find_executable() else { return "omp: not found".into() };
    let rings: Vec<String> = RINGS
        .iter()
        .filter_map(|(_, ring)| reading(ring).map(|s| format!("{ring} {} windows ({})", s.windows.len(), s.note)))
        .collect();
    let rings = if rings.is_empty() { "no usage for any ring".into() } else { rings.join("; ") };
    format!("omp: {} · {rings}", exe.display())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn usage_maps_onto_ring_ids_and_drops_what_cannot_be_drawn() {
        let readings = parse(&json!({"reports": [
            {"provider": "github-copilot", "fetchedAt": 5, "metadata": {"accountId": "a", "plan": "max"},
             "limits": [{"id": "copilot:premium", "label": "AI Credits",
                         "window": {"id": "monthly", "resetsAt": 1798761600000u64},
                         "amount": {"usedFraction": 1.2}},
                        {"id": "unmetered", "amount": {}}]},
            {"provider": "github-copilot", "limits": []},
            {"provider": "opencode-go", "limits": [{"id": "rolling-5h", "window": {"durationMs": 18000000},
                                                    "amount": {"usedFraction": 0.06}}]},
            {"provider": "somewhere-else", "limits": [{"id": "x", "amount": {"usedFraction": 0.5}}]}
        ]}));
        assert_eq!(readings.len(), 2);
        let (ring, copilot) = &readings[0];
        assert_eq!((*ring, copilot.windows.len(), copilot.windows[0].used), ("copilot", 1, 1.0));
        assert_eq!(copilot.windows[0].id, "premium_interactions");
        assert_eq!(copilot.windows[0].duration_ms, Some(31 * 86_400_000));
        assert_eq!(copilot.note, "a · max · via omp · 1 more account(s) not shown");
        assert_eq!(readings[1].1.windows[0].id, "rolling");
    }

    #[test]
    fn a_silent_or_broken_session_file_is_not_activity() {
        let dir = std::env::temp_dir().join(format!("codenotch-omp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let session = r#"{"provider":"github-copilot","state":"waiting","name":"n","detail":"m","since":1}"#;
        std::fs::write(dir.join("1.json"), session).unwrap();
        std::fs::write(dir.join("2.json"), "{").unwrap();
        std::fs::write(dir.join("3.json"), session).unwrap();
        let old = std::fs::File::options().write(true).open(dir.join("3.json")).unwrap();
        old.set_modified(SystemTime::now() - HEARTBEAT_STALE * 2).unwrap();
        let found = activity_in(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].provider.as_str(), found[0].state.as_str()), ("copilot", "waiting"));
    }
}
