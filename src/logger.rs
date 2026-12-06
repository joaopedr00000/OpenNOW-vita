use anyhow::{Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

pub const BUILD_ID: &str = "OPT01-LOGFIX-0036";
static LOG_OK: AtomicBool = AtomicBool::new(false);

struct SessionLogs {
    stream: File,
    frame: File,
}
static LOG_FILES: Mutex<Option<SessionLogs>> = Mutex::new(None);

pub fn logs_dir() -> PathBuf {
    if cfg!(target_os = "vita") {
        PathBuf::from("ux0:/data/opennow/logs/opt01-logfix")
    } else {
        PathBuf::from("opennow/logs/opt01-logfix")
    }
}
pub fn frame_stats_path() -> PathBuf {
    logs_dir().join("OPT01-LOGFIX-frame.log")
}
pub fn build_status() -> &'static str {
    if LOG_OK.load(Ordering::Acquire) { BUILD_ID } else { "OPT01-LOGFIX-0036 / LOG ERROR" }
}
fn timestamp() -> std::time::Duration {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default()
}
fn open_fresh(path: &std::path::Path) -> Result<File> {
    OpenOptions::new().create(true).write(true).truncate(true).open(path)
        .with_context(|| format!("cannot create {}", path.display()))
}
pub fn init() -> Result<()> {
    let dir = logs_dir();
    fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    // Both files are opened and stamped before any UI or streaming initialization.
    // The older build's files are untouched.
    let mut stream = open_fresh(&dir.join("OPT01-LOGFIX-stream.log"))?;
    let mut frame = open_fresh(&frame_stats_path())?;
    let session = format!("{}-{}", BUILD_ID, timestamp().as_micros());
    let header = format!("[BUILD] {BUILD_ID} session={session}\n");
    stream.write_all(header.as_bytes())?;
    frame.write_all(header.as_bytes())?;
    stream.flush()?;
    frame.flush()?;
    {
        let mut guard = LOG_FILES.lock().map_err(|_| anyhow::anyhow!("logger lock poisoned"))?;
        *guard = Some(SessionLogs { stream, frame });
    }
    LOG_OK.store(true, Ordering::Release);
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = format!("[FATAL PANIC] {info}");
        // Never block on the logger if the panic happened while holding its lock.
        if let Ok(mut guard) = LOG_FILES.try_lock() {
            if let Some(logs) = guard.as_mut() {
                let _ = writeln!(logs.stream, "{msg}");
                let _ = logs.stream.flush();
            }
        }
        default_hook(info);
    }));
    write_log("INFO", &format!("logger initialized build={BUILD_ID} session={session}"));
    Ok(())
}
fn report_failure(error: &std::io::Error) {
    LOG_OK.store(false, Ordering::Release);
    eprintln!("[LOG ERROR] {error}");
}
pub fn write_frame_stats(message: &str) {
    write_log("FRAME", message);
    if let Ok(mut guard) = LOG_FILES.lock() {
        if let Some(logs) = guard.as_mut() {
            if let Err(error) = writeln!(logs.frame, "{message}").and_then(|_| logs.frame.flush()) {
                report_failure(&error);
            }
        }
    }
}
pub fn write_log(level: &str, message: &str) {
    let line = format!("[{}] [{level}] {message}\n", timestamp().as_secs());
    eprint!("{line}");
    if let Ok(mut guard) = LOG_FILES.lock() {
        if let Some(logs) = guard.as_mut() {
            if let Err(error) = logs.stream.write_all(line.as_bytes()).and_then(|_| logs.stream.flush()) {
                report_failure(&error);
            }
        }
    }
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => {
        $crate::logger::write_log("INFO", &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => {
        $crate::logger::write_log("WARN", &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        $crate::logger::write_log("ERROR", &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_stream {
    ($($arg:tt)*) => {
        $crate::logger::write_log("STREAM", &format!($($arg)*))
    };
}
