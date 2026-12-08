//! The start-up clock: stage marks in milliseconds since `main`, plus how long the process had been alive before it
//! (from the kernel on macOS), so a first frame can be stated from the process start.

use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use nades_render::memory;

struct Clock {
    start: Instant,
    pre_main_ms: f64,
    marks: Mutex<Vec<(&'static str, f64)>>,
    /// The process's memory at each mark (macOS).
    memory: Mutex<Vec<(&'static str, memory::Footprint)>>,
}

static CLOCK: OnceLock<Clock> = OnceLock::new();
static LOG_MARKS: AtomicBool = AtomicBool::new(false);

pub fn enable_logs() {
    LOG_MARKS.store(true, Ordering::Relaxed);
}

pub fn init() {
    CLOCK.get_or_init(|| Clock { start: Instant::now(), pre_main_ms: pre_main_ms().unwrap_or(f64::NAN), marks: Mutex::new(Vec::new()), memory: Mutex::new(Vec::new()) });
}

fn clock() -> &'static Clock {
    CLOCK.get().expect("clock::init runs first in main")
}

/// Records `stage` now; returns its time in ms since `main`.
pub fn mark(stage: &'static str) -> f64 {
    let at = clock().start.elapsed().as_secs_f64() * 1e3;
    clock().marks.lock().expect("marks").push((stage, at));
    if let Some(footprint) = memory::footprint() {
        clock().memory.lock().expect("memory").push((stage, footprint));
    }
    if LOG_MARKS.load(Ordering::Relaxed) {
        eprintln!("{}", serde_json::json!({ "event": "startup_stage", "stage": stage, "elapsed_ms": at }));
    }
    at
}

/// Records `stage` as having happened `ago` ms before now (a moment another thread learns of late); returns its time
/// in ms since `main`.
#[cfg(feature = "gui")]
pub fn mark_ago(stage: &'static str, ago: f64) -> f64 {
    let at = clock().start.elapsed().as_secs_f64() * 1e3 - ago;
    let mut marks = clock().marks.lock().expect("marks");
    let place = marks.iter().position(|&(_, t)| t > at).unwrap_or(marks.len());
    marks.insert(place, (stage, at));
    at
}

/// The process's memory at each mark so far, in order.
pub fn memory() -> Vec<(&'static str, memory::Footprint)> {
    clock().memory.lock().expect("memory").clone()
}

/// The stages so far, in order.
pub fn marks() -> Vec<(&'static str, f64)> {
    clock().marks.lock().expect("marks").clone()
}

/// ms from the process start to `main` (dynamic linking, Rust's runtime set-up), or NaN where it cannot be read.
pub fn pre_main() -> f64 {
    clock().pre_main_ms
}

/// The marks and the pre-main time as one JSON line, for timing runs, with the memory at each mark (footprint and its
/// graphics share, MB) and the footprint's peak so far where it can be read.
pub fn json() -> String {
    let marks: Vec<String> = marks().iter().map(|(stage, at)| format!("[\"{stage}\",{at:.2}]")).collect();
    let pre = if pre_main().is_finite() { format!("{:.2}", pre_main()) } else { "null".into() };
    let memory: Vec<String> = memory().iter().map(|(stage, f)| format!("[\"{stage}\",{},{}]", f.now_mb(), memory::mb(f.graphics))).collect();
    let peak = memory::footprint().map_or("null".into(), |f| memory::mb(f.peak).to_string());
    format!("{{\"pre_main_ms\":{pre},\"marks\":[{}],\"memory\":[{}],\"peak_footprint_mb\":{peak}}}", marks.join(","), memory.join(","))
}

#[cfg(target_os = "macos")]
fn pre_main_ms() -> Option<f64> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64() * 1e3;
    // SAFETY: proc_pidinfo writes at most `size` bytes into the zeroed struct, and its return value is checked
    let started = unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let written = libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size);
        if written != size {
            return None;
        }
        info.pbi_start_tvsec as f64 * 1e3 + info.pbi_start_tvusec as f64 / 1e3
    };
    Some((now - started).max(0.0))
}

#[cfg(target_os = "linux")]
fn pre_main_ms() -> Option<f64> {
    let uptime_s: f64 = std::fs::read_to_string("/proc/uptime").ok()?.split_whitespace().next()?.parse().ok()?;
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // comm (field 2) may contain spaces or parentheses; locate its closing ')'
    let after_comm = stat.rsplit_once(')')?.1;
    // field 22 (starttime) is index 19 after field 2
    let start_ticks: u64 = after_comm.split_whitespace().nth(19)?.parse().ok()?;
    // SAFETY: sysconf(_SC_CLK_TCK) is a read-only POSIX query
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if hz <= 0 {
        return None;
    }
    let started_s = start_ticks as f64 / hz as f64;
    Some(((uptime_s - started_s) * 1e3).max(0.0))
}

#[cfg(target_os = "windows")]
fn pre_main_ms() -> Option<f64> {
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    impl FileTime {
        fn ticks(self) -> u64 {
            (u64::from(self.high) << 32) | u64::from(self.low)
        }
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn GetProcessTimes(process: *mut core::ffi::c_void, creation: *mut FileTime, exit: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
        fn GetSystemTimeAsFileTime(out: *mut FileTime);
    }
    let (mut creation, mut exit, mut kernel, mut user, mut now) = (FileTime::default(), FileTime::default(), FileTime::default(), FileTime::default(), FileTime::default());
    // SAFETY: valid out pointers for kernel32 process/system time queries
    unsafe {
        if GetProcessTimes(GetCurrentProcess(), &raw mut creation, &raw mut exit, &raw mut kernel, &raw mut user) == 0 {
            return None;
        }
        GetSystemTimeAsFileTime(&raw mut now);
    }
    // FILETIME is in 100-nanosecond intervals
    Some(now.ticks().saturating_sub(creation.ticks()) as f64 / 1e4)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn pre_main_ms() -> Option<f64> {
    None
}
