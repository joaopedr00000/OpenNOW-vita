use anyhow::{Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

pub const BUILD_ID: &str = "GV15L-0051";
static LOG_OK: AtomicBool = AtomicBool::new(false);
static DROPPED: AtomicU64 = AtomicU64::new(0);
enum Event { Line(String, Option<String>), End(SyncSender<()>) }
static TX: OnceLock<SyncSender<Event>> = OnceLock::new();
static SESSION_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn logs_dir() -> PathBuf {
    if cfg!(target_os = "vita") { PathBuf::from("ux0:/data/opennow/logs/gv15-offline") } else { PathBuf::from("opennow/logs/gv15-offline") }
}
pub fn frame_stats_path() -> PathBuf { SESSION_DIR.get().cloned().unwrap_or_else(logs_dir).join("GV15L-frame.log") }
pub fn build_status() -> &'static str { if LOG_OK.load(Ordering::Acquire) { BUILD_ID } else { "GV15L-0051 / LOG ERROR" } }
pub fn dropped() -> u64 { DROPPED.load(Ordering::Relaxed) }
fn timestamp() -> Duration { SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default() }
fn open_fresh(path: &std::path::Path) -> Result<File> {
    OpenOptions::new().create(true).write(true).truncate(true).open(path).with_context(|| format!("cannot create {}",path.display()))
}
pub fn init() -> Result<()> {
    let session=format!("{}-{}",BUILD_ID,timestamp().as_micros());
    let dir=logs_dir().join(&session);
    fs::create_dir_all(&dir)?;
    SESSION_DIR.set(dir.clone()).map_err(|_| anyhow::anyhow!("session directory already initialized"))?;
    let mut stream=open_fresh(&dir.join("GV15L-stream.log"))?;
    let mut frame=open_fresh(&frame_stats_path())?;
    let header=format!("[BUILD] {BUILD_ID} session={session}\n");
    stream.write_all(header.as_bytes())?; frame.write_all(header.as_bytes())?;
    stream.flush()?; frame.flush()?;
    let (tx,rx)=mpsc::sync_channel::<Event>(256);
    std::thread::Builder::new().name("opennow-log-writer".into()).spawn(move || {
        let mut stream=BufWriter::with_capacity(8192,stream);
        let mut frame=BufWriter::with_capacity(4096,frame);
        let mut last_flush=Instant::now();
        loop {
            let event=rx.recv_timeout(Duration::from_millis(250));
            let mut end=None;
            let result=match event {
                Ok(Event::Line(line,stats))=>stream.write_all(line.as_bytes()).and_then(|_| {
                    if let Some(stats)=stats { writeln!(frame,"{stats}") } else { Ok(()) }
                }),
                Ok(Event::End(ack))=>{end=Some(ack);Ok(())},
                Err(RecvTimeoutError::Timeout)=>Ok(()),
                Err(RecvTimeoutError::Disconnected)=>break
            };
            if result.is_err() { LOG_OK.store(false,Ordering::Release); }
            if end.is_some() || last_flush.elapsed()>=Duration::from_millis(250) {
                let s=stream.flush(); let f=frame.flush();
                if s.is_err() || f.is_err() { LOG_OK.store(false,Ordering::Release); }
                last_flush=Instant::now();
            }
            if let Some(ack)=end { let _=ack.try_send(());break; }
        }
    }).context("spawn log writer")?;
    TX.set(tx).map_err(|_| anyhow::anyhow!("logger already initialized"))?;
    LOG_OK.store(true,Ordering::Release);
    let hook=std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {write_log("FATAL",&format!("{info}"));hook(info);}));
    write_log("INFO",&format!("logger initialized build={BUILD_ID} session={session} path={}",dir.display()));
    Ok(())
}
fn enqueue(event:Event) {
    if let Some(tx)=TX.get() {
        if tx.try_send(event).is_err() {DROPPED.fetch_add(1,Ordering::Relaxed);}
    }
}
pub fn write_frame_stats(message:&str) {
    enqueue(Event::Line(format!("[{}] [FRAME] {message}\n",timestamp().as_secs()),Some(message.to_owned())));
}
pub fn write_log(level:&str,message:&str) {
    enqueue(Event::Line(format!("[{}] [{level}] {message}\n",timestamp().as_secs()),None));
}
pub fn shutdown() {
    if let Some(tx)=TX.get() {
        let (ack,rx)=mpsc::sync_channel(1);
        // Never stall on a full queue, even during shutdown.
        if tx.try_send(Event::End(ack)).is_ok() { let _=rx.recv_timeout(Duration::from_secs(1)); }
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
