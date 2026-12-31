//! The buttons of toasts that open a link. Windows tells them to nobody but
//! its own shell, so they are read from where it keeps the toasts:
//! `wpndatabase.db`, an SQLite database, undocumented. It is only read, with
//! the SQLite that is part of Windows. Should it change, toasts come without
//! buttons, as they do when anything here fails.
//!
//! Buttons an app answers itself are left out.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::null_mut;

use paw_core::NotificationButton;

// Not in the Windows metadata; `winsqlite3.h` of the Windows SDK.
#[link(name = "winsqlite3.dll", kind = "raw-dylib", modifiers = "+verbatim")]
unsafe extern "system" {
    fn sqlite3_open_v2(
        file: *const c_char,
        db: *mut *mut c_void,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close(db: *mut c_void) -> c_int;
    fn sqlite3_busy_timeout(db: *mut c_void, ms: c_int) -> c_int;
    fn sqlite3_errmsg(db: *mut c_void) -> *const c_char;
    fn sqlite3_prepare_v2(
        db: *mut c_void,
        sql: *const c_char,
        len: c_int,
        statement: *mut *mut c_void,
        rest: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_bind_int64(statement: *mut c_void, index: c_int, value: i64) -> c_int;
    fn sqlite3_step(statement: *mut c_void) -> c_int;
    fn sqlite3_column_blob(statement: *mut c_void, column: c_int) -> *const c_void;
    fn sqlite3_column_bytes(statement: *mut c_void, column: c_int) -> c_int;
    fn sqlite3_finalize(statement: *mut c_void) -> c_int;
}

const OK: c_int = 0;
const ROW: c_int = 100;
const OPEN_READONLY: c_int = 1;
const BUSY_MS: c_int = 200;

/// As many as Windows shows.
const MOST: usize = 5;

/// The buttons of the toast the listener gives this id.
pub(super) fn of_toast(id: u32) -> Vec<NotificationButton> {
    let Some(folder) = std::env::var_os("LOCALAPPDATA") else {
        return Vec::new();
    };
    let file =
        std::path::Path::new(&folder).join(r"Microsoft\Windows\Notifications\wpndatabase.db");
    match payload(&file.to_string_lossy(), id) {
        Ok(text) => text.map(|text| read(&text)).unwrap_or_default(),
        Err(err) => {
            log::debug!("the buttons of a notification: {err}");
            Vec::new()
        }
    }
}

/// What the app gave Windows to show, XML.
fn payload(file: &str, id: u32) -> Result<Option<String>, String> {
    const QUERY: &CStr = c"SELECT Payload FROM Notification WHERE Id = ?1 AND Type = 'toast'";
    let file = CString::new(file).map_err(|err| err.to_string())?;
    unsafe {
        let mut db = null_mut();
        let opened = sqlite3_open_v2(file.as_ptr(), &mut db, OPEN_READONLY, std::ptr::null());
        let result = if opened == OK {
            sqlite3_busy_timeout(db, BUSY_MS);
            let mut statement = null_mut();
            let mut found = Ok(None);
            if sqlite3_prepare_v2(db, QUERY.as_ptr(), -1, &mut statement, null_mut()) == OK {
                sqlite3_bind_int64(statement, 1, id.into());
                if sqlite3_step(statement) == ROW {
                    let bytes = sqlite3_column_blob(statement, 0).cast::<u8>();
                    let len = sqlite3_column_bytes(statement, 0).max(0) as usize;
                    if !bytes.is_null() {
                        let bytes = std::slice::from_raw_parts(bytes, len);
                        found = Ok(Some(String::from_utf8_lossy(bytes).into_owned()));
                    }
                }
            } else {
                found = Err(error(db));
            }
            sqlite3_finalize(statement);
            found
        } else {
            Err(error(db))
        };
        // Also of one that did not open.
        sqlite3_close(db);
        result
    }
}

unsafe fn error(db: *mut c_void) -> String {
    let text = unsafe { sqlite3_errmsg(db) };
    if text.is_null() {
        return "no memory".into();
    }
    unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}

/// The buttons in a toast's XML that open a link.
fn read(toast: &str) -> Vec<NotificationButton> {
    let Ok(document) = roxmltree::Document::parse(toast.trim_start_matches('\u{feff}')) else {
        return Vec::new();
    };
    (document.descendants())
        .filter(|node| node.has_tag_name("action"))
        .filter(|node| {
            let is = |name, value: &str| {
                (node.attribute(name)).is_some_and(|v: &str| v.eq_ignore_ascii_case(value))
            };
            // Those of the toast's own menu are no buttons; one beside a
            // field sends what is typed there.
            is("activationType", "protocol")
                && !is("placement", "contextMenu")
                && node.attribute("hint-inputId").is_none()
        })
        .filter_map(|node| {
            let label = node.attribute("content")?.trim();
            let link = node.attribute("arguments")?.trim();
            // A name of a text in the app's resources is none to show.
            let shown = !label.is_empty() && !label.starts_with("ms-resource:");
            (shown && is_link(link)).then(|| NotificationButton {
                label: label.into(),
                link: link.into(),
            })
        })
        .take(MOST)
        .collect()
}

/// Whether a text is a link, and not a file or a program: any app may send a
/// notification.
fn is_link(text: &str) -> bool {
    let Some((scheme, rest)) = text.split_once(':') else {
        return false;
    };
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.');
    // One letter is a drive.
    scheme.len() > 1
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.chars().all(allowed)
        && !rest.is_empty()
        && !["file", "shell"].contains(&scheme.to_ascii_lowercase().as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_buttons_that_open_links() {
        let toast = r#"<toast><visual><binding template="ToastGeneric"><text>Hi</text>
            </binding></visual><actions>
            <action content="Update" activationType="protocol" arguments="app://update?a=1&amp;b=2"/>
            <action content="Reply" activationType="foreground" arguments="reply"/>
            <action content="Later" arguments="later"/>
            <action content="Settings" activationType="Protocol" placement="contextMenu"
                arguments="app://settings"/>
            <action content="" activationType="protocol" arguments="app://picture"/>
            <action content="Run" activationType="protocol" arguments="C:\Windows\notepad.exe"/>
            </actions></toast>"#;
        let button = NotificationButton {
            label: "Update".into(),
            link: "app://update?a=1&b=2".into(),
        };
        assert_eq!(read(toast), [button]);
        assert!(read("<toast").is_empty());
    }

    #[test]
    fn files_are_no_links() {
        assert!(is_link("https://example.com") && is_link("ms-settings:display"));
        for text in [
            r"C:\a.exe",
            "file:///C:/a.exe",
            "Shell:startup",
            "notepad.exe",
            r"\\server\a",
            "a b:c",
            "app:",
        ] {
            assert!(!is_link(text), "{text}");
        }
    }

    #[test]
    fn a_database_that_is_not_there_is_no_harm() {
        assert!(payload(r"C:\none\none.db", 1).is_err());
    }
}
