//! One running copy per sign-in session.
//!
//! A second `pawsession` can be started behind our back: Explorer, started
//! while no shell window exists (say, from the dock's Files), runs the
//! configured shell, which is us. A second copy would run the startup
//! programs again and put up a second desktop, so it must step aside.

use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
use windows::core::HSTRING;

/// Held while this copy runs; released when dropped or at exit.
pub struct Instance(HANDLE);

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::Threading::ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// Becomes *the* copy named `name` in this session, waiting up to `wait`
/// for a previous one to exit (a restart). `None`: another copy runs.
pub fn acquire(name: &str, wait: Duration) -> Option<Instance> {
    let name = HSTRING::from(format!("Local\\PawShell.{name}"));
    let mutex = match unsafe { CreateMutexW(None, false, &name) } {
        Ok(mutex) => mutex,
        Err(err) => {
            // Cannot tell: better run than leave the user without a shell.
            log::warn!("single-instance check failed: {err}");
            return Some(Instance(HANDLE::default()));
        }
    };
    let waited = unsafe { WaitForSingleObject(mutex, wait.as_millis() as u32) };
    if waited == WAIT_OBJECT_0 || waited == WAIT_ABANDONED {
        Some(Instance(mutex))
    } else {
        unsafe {
            let _ = CloseHandle(mutex);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_copy_steps_aside_until_the_first_exits() {
        let name = format!("Test.{}", std::process::id());
        let first = acquire(&name, Duration::ZERO).expect("first copy");
        // Another thread stands for another process (the mutex is per thread).
        let other = name.clone();
        let blocked = std::thread::spawn(move || acquire(&other, Duration::ZERO).is_none())
            .join()
            .unwrap();
        assert!(blocked);
        drop(first);
        let other = name.clone();
        let taken = std::thread::spawn(move || acquire(&other, Duration::from_secs(1)).is_some())
            .join()
            .unwrap();
        assert!(taken);
    }
}
