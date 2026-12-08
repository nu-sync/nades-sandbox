//! Lightweight Chrome Trace Event / Perfetto JSON exporter (`--trace <path>`).
//!
//! Zero cost when disabled (a single relaxed atomic load). When enabled, records
//! Complete (`X`), Instant (`i`), and Counter (`C`) events across threads and
//! writes `{"traceEvents":[...]}` on exit for inspection in `ui.perfetto.dev`
//! or `chrome://tracing`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use serde::Serialize;

static ENABLED: AtomicBool = AtomicBool::new(false);
static STATE: OnceLock<TraceState> = OnceLock::new();
static NEXT_TID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static THREAD_ID: u64 = NEXT_TID.fetch_add(1, Ordering::Relaxed);
}

struct TraceState {
    path: PathBuf,
    origin: Instant,
    pid: u32,
    events: Mutex<Vec<TraceEvent>>,
}

#[derive(Debug, Clone, Serialize)]
struct TraceEvent {
    name: String,
    cat: &'static str,
    ph: &'static str,
    ts: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    dur: Option<f64>,
    pid: u32,
    tid: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    args: Option<serde_json::Value>,
}

/// Enables trace recording to `path`, anchored at `origin`.
pub fn init(path: PathBuf, origin: Instant) {
    let _ = STATE.set(TraceState {
        path,
        origin,
        pid: std::process::id(),
        events: Mutex::new(Vec::with_capacity(2048)),
    });
    ENABLED.store(true, Ordering::Release);
}

/// Returns whether `--trace` is active.
#[inline]
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

fn tid() -> u64 {
    THREAD_ID.with(|id| *id)
}

fn us_since(origin: Instant, at: Instant) -> f64 {
    at.saturating_duration_since(origin).as_secs_f64() * 1e6
}

/// Records a Complete (`X`) span starting at `start` lasting `dur`.
pub fn span(cat: &'static str, name: impl Into<String>, start: Instant, dur: Duration) {
    if !enabled() {
        return;
    }
    let Some(state) = STATE.get() else { return };
    let ev = TraceEvent {
        name: name.into(),
        cat,
        ph: "X",
        ts: us_since(state.origin, start),
        dur: Some(dur.as_secs_f64() * 1e6),
        pid: state.pid,
        tid: tid(),
        args: None,
    };
    state.events.lock().expect("trace events").push(ev);
}

/// Records an Instant (`i`) event at `at`.
pub fn instant(cat: &'static str, name: impl Into<String>, at: Instant) {
    if !enabled() {
        return;
    }
    let Some(state) = STATE.get() else { return };
    let ev = TraceEvent {
        name: name.into(),
        cat,
        ph: "i",
        ts: us_since(state.origin, at),
        dur: None,
        pid: state.pid,
        tid: tid(),
        args: None,
    };
    state.events.lock().expect("trace events").push(ev);
}

/// Imports startup stage marks and memory snapshots from [`crate::clock`].
pub fn record_startup_clock() {
    if !enabled() {
        return;
    }
    let Some(state) = STATE.get() else { return };
    let mut events = state.events.lock().expect("trace events");
    let pre = crate::clock::pre_main();
    if pre.is_finite() && pre > 0.0 {
        events.push(TraceEvent {
            name: "pre_main".into(),
            cat: "startup",
            ph: "X",
            ts: 0.0,
            dur: Some(pre * 1e3),
            pid: state.pid,
            tid: 1,
            args: None,
        });
    }
    let offset_us = if pre.is_finite() && pre > 0.0 { pre * 1e3 } else { 0.0 };
    let marks = crate::clock::marks();
    let mut prev_ms = 0.0f64;
    for (stage, at_ms) in &marks {
        let dur_ms = (at_ms - prev_ms).max(0.0);
        events.push(TraceEvent {
            name: (*stage).into(),
            cat: "startup",
            ph: "X",
            ts: offset_us + prev_ms * 1e3,
            dur: Some(dur_ms * 1e3),
            pid: state.pid,
            tid: 1,
            args: None,
        });
        prev_ms = *at_ms;
    }
    let mem = crate::clock::memory();
    for (stage, f) in mem {
        let at_ms = marks.iter().find(|(s, _)| *s == stage).map_or(0.0, |(_, ms)| *ms);
        events.push(TraceEvent {
            name: "memory_mb".into(),
            cat: "memory",
            ph: "C",
            ts: offset_us + at_ms * 1e3,
            dur: None,
            pid: state.pid,
            tid: 0,
            args: Some(serde_json::json!({
                "footprint_mb": f.now_mb(),
                "graphics_mb": nades_render::memory::mb(f.graphics),
            })),
        });
    }
}

/// Flushes recorded events to the configured JSON file. No-op when tracing is disabled.
pub fn flush() -> Result<()> {
    if !enabled() {
        return Ok(());
    }
    let Some(state) = STATE.get() else { return Ok(()) };
    record_startup_clock();
    let events = state.events.lock().expect("trace events");
    write_trace_file(&state.path, &events)
}

fn write_trace_file(path: &Path, events: &[TraceEvent]) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let payload = serde_json::json!({ "traceEvents": events });
    let bytes = serde_json::to_vec(&payload)?;
    std::fs::write(path, bytes).with_context(|| format!("writing trace {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_valid_chrome_trace_json() {
        let dir = std::env::temp_dir().join(format!("nades-trace-test-{}", std::process::id()));
        let path = dir.join("out.json");
        let events = vec![
            TraceEvent {
                name: "stage:map_upload".into(),
                cat: "video",
                ph: "X",
                ts: 1200.0,
                dur: Some(34500.0),
                pid: 42,
                tid: 1,
                args: None,
            },
            TraceEvent {
                name: "memory_mb".into(),
                cat: "memory",
                ph: "C",
                ts: 35700.0,
                dur: None,
                pid: 42,
                tid: 0,
                args: Some(serde_json::json!({ "footprint_mb": 512.0, "graphics_mb": 400.0 })),
            },
        ];
        write_trace_file(&path, &events).unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let arr = parsed["traceEvents"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["ph"], "X");
        assert_eq!(arr[0]["name"], "stage:map_upload");
        assert_eq!(arr[1]["ph"], "C");
        assert_eq!(arr[1]["args"]["footprint_mb"], 512.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
