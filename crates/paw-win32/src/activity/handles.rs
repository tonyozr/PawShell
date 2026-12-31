//! What kinds of system objects a process has open, by the kernel's names
//! of them: some say what it does.

use std::collections::HashMap;
use std::sync::OnceLock;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(
        process: HANDLE,
        class: u32,
        info: *mut u8,
        len: u32,
        returned: *mut u32,
    ) -> i32;
    fn NtQueryObject(
        object: HANDLE,
        class: u32,
        info: *mut u64,
        len: u32,
        returned: *mut u32,
    ) -> i32;
}

/// ProcessHandleInformation.
const HANDLES: u32 = 51;
/// ObjectTypesInformation.
const TYPES: u32 = 3;

// In 8-byte words, as the system lays them out (64-bit).
/// Their number and a reserved word come first.
const FIRST_HANDLE: usize = 2;
const HANDLE_WORDS: usize = 5;
/// The word with a handle's access and type.
const HANDLE_TYPE: usize = 3;
const TYPE_WORDS: usize = 13;
/// The byte of a type's number.
const TYPE_NUMBER: usize = 0x5A;

/// How many objects of a type a process has open; `None` when it may not
/// be asked, or there is no such type.
pub(super) fn count(pid: u32, kind: &str) -> Option<usize> {
    let kind = *types().get(kind)?;
    let info = unsafe {
        let process = OpenProcess(PROCESS_QUERY_INFORMATION, false, pid).ok()?;
        let info = read(|to, len, needed| {
            NtQueryInformationProcess(process, HANDLES, to.cast(), len, needed)
        });
        let _ = CloseHandle(process);
        info?
    };
    let number = *info.first()? as usize;
    let handles = info.get(FIRST_HANDLE..)?.as_chunks::<HANDLE_WORDS>().0;
    let of_kind = |handle: &&[u64; HANDLE_WORDS]| (handle[HANDLE_TYPE] >> 32) as u32 == kind;
    Some(handles.iter().take(number).filter(of_kind).count())
}

/// The numbers of the kinds of objects there are.
fn types() -> &'static HashMap<String, u32> {
    static KNOWN: OnceLock<HashMap<String, u32>> = OnceLock::new();
    KNOWN.get_or_init(|| {
        let ask =
            |to, len, needed| unsafe { NtQueryObject(HANDLE::default(), TYPES, to, len, needed) };
        let info = read(ask).unwrap_or_default();
        let base = info.as_ptr() as usize;
        let number = info.first().map_or(0, |n| *n as u32);
        let mut all = HashMap::new();
        // Each has its name after it, then the next one, aligned.
        let mut at = 1;
        for _ in 0..number {
            let Some(kind) = info.get(at..at + TYPE_WORDS) else {
                break;
            };
            // UNICODE_STRING: length and room in bytes, and where it is.
            let (len, room) = (kind[0] as u16, (kind[0] >> 16) as u16);
            let Some(name) = (kind[1] as usize).checked_sub(base) else {
                break;
            };
            let unit = |i: usize| {
                let byte = name + i * 2;
                Some((info.get(byte / 8)? >> (byte % 8 * 8)) as u16)
            };
            let text: Vec<u16> = (0..usize::from(len) / 2).map_while(unit).collect();
            let id = (kind[TYPE_NUMBER / 8] >> (TYPE_NUMBER % 8 * 8)) as u8;
            all.insert(String::from_utf16_lossy(&text), id.into());
            at = (name + usize::from(room)).div_ceil(8);
        }
        all
    })
}

/// Asks with more and more room, until it is enough.
fn read(ask: impl Fn(*mut u64, u32, *mut u32) -> i32) -> Option<Vec<u64>> {
    let mut buffer = vec![0u64; 4 * 1024];
    for _ in 0..6 {
        let mut needed = 0u32;
        let status = ask(
            buffer.as_mut_ptr(),
            size_of_val(buffer.as_slice()) as u32,
            &mut needed,
        );
        if status >= 0 {
            return Some(buffer);
        }
        let words = (needed as usize / 8 + 1024).max(buffer.len() * 2);
        // Not the kind of failure more room helps with.
        if words > 8 * 1024 * 1024 {
            return None;
        }
        buffer = vec![0; words];
    }
    None
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::Threading::CreateMutexW;

    use super::*;

    #[test]
    fn counts_what_is_open() {
        let own = std::process::id();
        let before = count(own, "Mutant").unwrap();
        let some: Vec<HANDLE> = (0..50)
            .map(|_| unsafe { CreateMutexW(None, false, None) }.unwrap())
            .collect();
        // Other tests may open and close a few meanwhile.
        assert!(count(own, "Mutant").unwrap() >= before + 40);
        for one in some {
            let _ = unsafe { CloseHandle(one) };
        }
        assert_eq!(count(own, "No such thing"), None);
        assert!(types().contains_key("Composition"));
    }
}
