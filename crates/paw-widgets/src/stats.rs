//! What the system widgets show: the processor's load and the memory in
//! use, from the platform (Windows: `GetSystemTimes`,
//! `GlobalMemoryStatusEx`; Linux: `/proc`). None where there is no way yet.

/// The processor's load between two samples.
#[derive(Default)]
pub struct Cpu {
    last: Option<(u64, u64)>,
}

impl Cpu {
    /// The share of time busy since the last sample (0 to 1); none the
    /// first time.
    pub fn sample(&mut self) -> Option<f32> {
        let (idle, total) = times()?;
        let last = self.last.replace((idle, total));
        let (idle0, total0) = last?;
        let all = total.saturating_sub(total0);
        (all > 0).then(|| 1. - idle.saturating_sub(idle0) as f32 / all as f32)
    }
}

/// Idle and total time, in the platform's units.
#[cfg(windows)]
fn times() -> Option<(u64, u64)> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::GetSystemTimes;
    let (mut idle, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: three valid out-pointers.
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
    let v = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    // Kernel time includes the idle time.
    Some((v(idle), v(kernel) + v(user)))
}

#[cfg(target_os = "linux")]
fn times() -> Option<(u64, u64)> {
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    let line = stat.lines().next()?.strip_prefix("cpu ")?;
    let v: Vec<u64> = line
        .split_whitespace()
        .filter_map(|n| n.parse().ok())
        .collect();
    // user nice system idle iowait irq softirq steal
    let idle = v.get(3)? + v.get(4).unwrap_or(&0);
    Some((idle, v.iter().take(8).sum()))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn times() -> Option<(u64, u64)> {
    None
}

/// The share of memory in use (0 to 1).
#[cfg(windows)]
pub fn memory() -> Option<f32> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: a valid out-pointer with its length set.
    unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
    let total = status.ullTotalPhys as f64;
    (total > 0.).then(|| (1. - status.ullAvailPhys as f64 / total) as f32)
}

#[cfg(target_os = "linux")]
pub fn memory() -> Option<f32> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let field = |name: &str| -> Option<f64> {
        info.lines()
            .find_map(|l| l.strip_prefix(name))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    };
    let (total, available) = (field("MemTotal:")?, field("MemAvailable:")?);
    (total > 0.).then(|| (1. - available / total) as f32)
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn memory() -> Option<f32> {
    None
}
