//! Crash reports. A panic inside a Win32 window procedure cannot unwind and
//! kills the process with 0xC0000409, leaving nothing behind but an offset
//! in the event log; this hook writes the message, the thread and a
//! backtrace to `%LOCALAPPDATA%\PawShell\crashes\` (Unix:
//! `$XDG_STATE_HOME/PawShell/crashes`) before that happens.

use std::backtrace::Backtrace;
use std::io::Write as _;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// Where crash reports go.
pub fn crash_dir() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        dirs::data_local_dir()
    } else {
        dirs::state_dir().or_else(dirs::data_local_dir)
    }?;
    Some(base.join("PawShell").join("crashes"))
}

/// Installs the panic hook for program `app`. Keeps the default hook too,
/// so the panic still shows on stderr and in the log.
pub fn install(app: &'static str) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = Backtrace::force_capture();
        let thread = std::thread::current();
        let report = format!(
            "{app} {version} crashed\n\
             thread: {thread}\n\
             {info}\n\n\
             backtrace:\n{backtrace}\n",
            version = env!("CARGO_PKG_VERSION"),
            thread = thread.name().unwrap_or("<unnamed>"),
        );
        log::error!("{info}");
        if let Some(path) = write_report(app, &report) {
            log::error!("crash report: {}", path.display());
        }
        previous(info);
    }));
}

fn write_report(app: &str, report: &str) -> Option<PathBuf> {
    let dir = crash_dir()?;
    std::fs::create_dir_all(&dir).ok()?;
    // Milliseconds plus a counter: a panic often cascades into a second
    // one (an abort) within the same second, and the first one matters.
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis();
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = dir.join(format!("{app}-{stamp}-{n}.txt"));
    let mut file = std::fs::File::create(&path).ok()?;
    file.write_all(report.as_bytes()).ok()?;
    prune(&dir);
    Some(path)
}

/// Keeps the 30 newest reports.
fn prune(dir: &std::path::Path) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<_> = read
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort();
    let excess = files.len().saturating_sub(30);
    for (_, path) in files.into_iter().take(excess) {
        let _ = std::fs::remove_file(path);
    }
}

/// Reports newer than `since`, newest first (for "PawShell crashed" notices).
pub fn reports_since(since: SystemTime) -> Vec<PathBuf> {
    let Some(dir) = crash_dir() else {
        return Vec::new();
    };
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<_> = read
        .flatten()
        .filter_map(|e| {
            let modified = e.metadata().ok()?.modified().ok()?;
            (modified >= since).then(|| (modified, e.path()))
        })
        .collect();
    files.sort();
    files.into_iter().rev().map(|(_, p)| p).collect()
}
