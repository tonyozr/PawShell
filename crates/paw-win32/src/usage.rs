//! What the user opens often, and finding files, from what Windows keeps:
//! the counts of started programs behind Start's list of the most used
//! (`UserAssist`), and Windows Search.
//!
//! Windows counts by itself what is started through `ShellExecuteEx` with
//! `SEE_MASK_FLAG_LOG_USAGE`, Explorer there or not. Its privacy switch
//! (not tracking programs) is kept to: nothing is told then.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use paw_core::AppEntry;
use paw_core::catalog::Installed;
use paw_core::usage::score;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSIDFromProgID, COINIT_APARTMENTTHREADED, CoCreateInstance,
    CoInitializeEx, DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPPARAMS, IDispatch,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_DWORD, RegCloseKey, RegEnumValueW, RegGetValueW,
    RegOpenKeyExW,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, GUID, PCWSTR, PWSTR, w};

use crate::app_groups;
use crate::apps::{self, Started};
use crate::uninstall;

/// Installed apps (see [`apps::launchable`]), how much each is used, and
/// where they belong.
pub fn installed() -> Installed {
    // The slowest to answer, and needed last: asked meanwhile.
    let openers = std::thread::spawn(app_groups::openers);
    let (apps, programs) = apps::launchable_with_programs();
    let usage = if tracks_programs() {
        let now = SystemTime::now();
        let counts: Vec<(String, f32)> = counted()
            .into_iter()
            .map(|(name, runs, last)| (name, score(runs, last, now)))
            .collect();
        assign(&apps, &programs, &counts)
    } else {
        HashMap::new()
    };
    let mut shortcuts = HashMap::new();
    let mut folders = HashMap::new();
    for (target, (shortcut, folder)) in app_groups::folders(&apps, &programs) {
        if !folder.is_empty() {
            folders.insert(target.clone(), folder);
        }
        shortcuts.insert(target, shortcut);
    }
    let removals = uninstall::removals(&apps, &programs);
    let openers = openers.join().unwrap_or_default();
    let categories = app_groups::categories(&apps, &programs, &folders, &openers);
    Installed {
        apps,
        usage,
        folders,
        shortcuts,
        categories,
        removals,
    }
}

/// Gives each app the best score of what stands for it. Windows counts an
/// app by its id, its program, or both.
fn assign(
    apps: &[AppEntry],
    programs: &HashMap<PathBuf, Started>,
    counts: &[(String, f32)],
) -> HashMap<PathBuf, f32> {
    let mut by_id: HashMap<String, &AppEntry> = HashMap::new();
    let mut by_program: HashMap<&str, (&str, &AppEntry)> = HashMap::new();
    for app in apps {
        if let Some(id) = apps::folder_id(&app.target) {
            by_id.insert(id.to_lowercase(), app);
        }
        // One program may be several apps (a browser's web apps): it is the
        // one started with the least.
        if let Some((program, arguments)) = programs.get(&app.target) {
            let held = by_program.entry(program).or_insert((arguments, app));
            if arguments.len() < held.0.len() {
                *held = (arguments, app);
            }
        }
    }
    let mut usage: HashMap<PathBuf, f32> = HashMap::new();
    for (name, score) in counts {
        let app = by_id
            .get(name)
            .or_else(|| {
                let (family, _) = apps::in_package(name)?;
                let mut of_it = by_id
                    .iter()
                    .filter(|(id, _)| id.split_once('!').is_some_and(|(f, _)| f == family));
                // A package of several apps does not tell which.
                of_it
                    .next()
                    .filter(|_| of_it.next().is_none())
                    .map(|(_, a)| a)
            })
            .copied()
            .or_else(|| Some(by_program.get(name.as_str())?.1));
        if let Some(app) = app {
            let best = usage.entry(app.target.clone()).or_default();
            *best = best.max(*score);
        }
    }
    usage
}

/// What Windows counted: an app's id or a program's path in lower case, how
/// often it was started, and when last.
fn counted() -> Vec<(String, u32, SystemTime)> {
    /// Programs (the other one Windows writes is about shortcuts, which
    /// are counted here too).
    const COUNTS: PCWSTR = w!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\UserAssist\{CEBFF5CD-ACE2-4F4F-9178-9926F41749EA}\Count"
    );
    let mut folders = HashMap::new();
    let mut out = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, COUNTS, None, KEY_READ, &mut key) != ERROR_SUCCESS {
            return out;
        }
        for index in 0.. {
            let mut name = [0u16; 1024];
            let mut name_len = name.len() as u32;
            let mut data = [0u8; 256];
            let mut data_len = data.len() as u32;
            let result = RegEnumValueW(
                key,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut name_len,
                None,
                None,
                Some(data.as_mut_ptr()),
                Some(&mut data_len),
            );
            if result == windows::Win32::Foundation::ERROR_NO_MORE_ITEMS {
                break;
            }
            if result != ERROR_SUCCESS {
                if index > 10_000 {
                    break;
                }
                continue;
            }
            let Some((runs, last)) = parse_count(&data[..data_len as usize]) else {
                continue;
            };
            let name = rot13(&String::from_utf16_lossy(&name[..name_len as usize]));
            out.push((with_folder(&name, &mut folders).to_lowercase(), runs, last));
        }
        let _ = RegCloseKey(key);
    }
    out
}

/// How often, and when last. `None`: never, or not a count.
fn parse_count(data: &[u8]) -> Option<(u32, SystemTime)> {
    if data.len() < 72 {
        return None;
    }
    let runs = i32::from_le_bytes(data[4..8].try_into().ok()?);
    let last = u64::from_le_bytes(data[60..68].try_into().ok()?);
    // 100 ns since 1601.
    const TO_1970: u64 = 116_444_736_000_000_000;
    let since = last.checked_sub(TO_1970)?;
    let last = SystemTime::UNIX_EPOCH.checked_add(Duration::from_micros(since / 10))?;
    (runs > 0).then_some((runs as u32, last))
}

/// The registry has the names so.
fn rot13(text: &str) -> String {
    let turn = |c: char, a: u8| ((c as u8 - a + 13) % 26 + a) as char;
    text.chars()
        .map(|c| match c {
            'a'..='z' => turn(c, b'a'),
            'A'..='Z' => turn(c, b'A'),
            _ => c,
        })
        .collect()
}

/// `{known folder}\rest` as a path; any other name as it is.
fn with_folder(name: &str, folders: &mut HashMap<String, Option<PathBuf>>) -> String {
    if let Some((guid, rest)) = name.strip_prefix('{').and_then(|n| n.split_once("}\\"))
        && let Some(folder) = folders
            .entry(guid.to_string())
            .or_insert_with(|| apps::known_folder(&GUID::try_from(guid).ok()?))
    {
        return folder.join(rest).to_string_lossy().into_owned();
    }
    name.to_string()
}

/// Whether Windows is to remember which programs are started: unless
/// Explorer's setting says otherwise.
fn tracks_programs() -> bool {
    let mut value = 1u32;
    let mut size = size_of::<u32>() as u32;
    let _ = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"),
            w!("Start_TrackProgs"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    value != 0
}

// --- Files -----------------------------------------------------------------

/// Files that may match one of the queries by name, from the index, changed
/// last first. May take a moment.
pub fn find_files(queries: &[String], limit: usize) -> Vec<PathBuf> {
    let Some(sql) = query(queries, limit) else {
        return Vec::new();
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    match rows(&sql) {
        Ok(urls) => (urls.iter())
            .filter_map(|url| Some(url.strip_prefix("file:")?.replace('/', "\\").into()))
            .collect(),
        // Nothing out of the ordinary: the service can be turned off.
        Err(err) => {
            log::debug!("Windows Search: {err}");
            Vec::new()
        }
    }
}

/// The words of a query, in lower case, with nothing in them that means
/// something to the index.
fn words(query: &str) -> Vec<String> {
    query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// Asks the index for files with every word of one of the queries at the
/// start of a word of their names.
fn query(queries: &[String], limit: usize) -> Option<String> {
    let any: Vec<String> = queries
        .iter()
        .map(|q| words(q))
        .filter(|words| !words.is_empty())
        .map(|words| {
            let all: Vec<String> = words.iter().map(|w| format!("\"{w}*\"")).collect();
            format!("CONTAINS(System.FileName, '{}')", all.join(" AND "))
        })
        .collect();
    (!any.is_empty()).then(|| {
        format!(
            "SELECT TOP {limit} System.ItemUrl FROM SYSTEMINDEX WHERE SCOPE='file:' \
             AND System.ItemType <> '.lnk' AND ({}) ORDER BY System.DateModified DESC",
            any.join(" OR ")
        )
    })
}

/// The first column of what the index answers. Windows Search speaks OLE
/// DB; ADO, which comes with Windows, is the short way to it.
fn rows(sql: &str) -> windows::core::Result<Vec<String>> {
    let mut found = Vec::new();
    unsafe {
        let class = CLSIDFromProgID(w!("ADODB.Connection"))?;
        let connection: IDispatch = CoCreateInstance(&class, None, CLSCTX_INPROC_SERVER)?;
        let source = "Provider=Search.CollatorDSO;Extended Properties='Application=Windows';";
        call(&connection, w!("Open"), DISPATCH_METHOD, &[source.into()])?;
        let answer = call(&connection, w!("Execute"), DISPATCH_METHOD, &[sql.into()])?;
        let answer = IDispatch::try_from(&answer)?;
        let get = |from: &IDispatch, name| call(from, name, DISPATCH_PROPERTYGET, &[]);
        let fields = IDispatch::try_from(&get(&answer, w!("Fields"))?)?;
        let field = call(&fields, w!("Item"), DISPATCH_PROPERTYGET, &[0i32.into()])?;
        let field = IDispatch::try_from(&field)?;
        while !bool::try_from(&get(&answer, w!("EOF"))?)? {
            if let Ok(text) = BSTR::try_from(&get(&field, w!("Value"))?) {
                found.push(text.to_string());
            }
            call(&answer, w!("MoveNext"), DISPATCH_METHOD, &[])?;
        }
        let _ = call(&connection, w!("Close"), DISPATCH_METHOD, &[]);
    }
    Ok(found)
}

/// Calls a method, or reads a property, by name. `args` in reverse order.
unsafe fn call(
    object: &IDispatch,
    name: PCWSTR,
    how: DISPATCH_FLAGS,
    args: &[VARIANT],
) -> windows::core::Result<VARIANT> {
    let mut id = 0;
    let mut result = VARIANT::default();
    let params = DISPPARAMS {
        rgvarg: args.as_ptr().cast_mut(),
        cArgs: args.len() as u32,
        ..Default::default()
    };
    unsafe {
        object.GetIDsOfNames(&GUID::zeroed(), &name, 1, 0, &mut id)?;
        object.Invoke(
            id,
            &GUID::zeroed(),
            0,
            how,
            &params,
            Some(&mut result),
            None,
            None,
        )?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_counts() {
        let mut data = [0u8; 72];
        assert!(parse_count(&data).is_none());
        data[4] = 7;
        assert!(parse_count(&data).is_none(), "never started");
        data[60..68].copy_from_slice(&116_444_736_010_000_000u64.to_le_bytes());
        let (runs, last) = parse_count(&data).unwrap();
        assert_eq!(runs, 7);
        assert_eq!(last, SystemTime::UNIX_EPOCH + Duration::from_secs(1));
        assert!(parse_count(&data[..16]).is_none());
        assert_eq!(rot13("Puebzr!Ncc_1"), "Chrome!App_1");
    }

    #[test]
    fn finds_whose_a_count_is() {
        let app = |id: &str| AppEntry {
            name: id.into(),
            target: format!(r"shell:AppsFolder\{id}").into(),
            children: Vec::new(),
        };
        let apps = [
            app("Chrome"),
            app("Chrome._crx_abc"),
            app("Some.Music_hash!App"),
        ];
        let chrome = r"c:\chrome\chrome.exe".to_string();
        let programs = HashMap::from([
            (apps[0].target.clone(), (chrome.clone(), String::new())),
            (
                apps[1].target.clone(),
                (chrome.clone(), "--app-id=abc".into()),
            ),
        ]);
        let counts = [
            ("chrome".to_string(), 3.),
            (chrome, 5.),
            (
                r"c:\program files\windowsapps\some.music_1.2_x64__hash\music.exe".into(),
                2.,
            ),
            (r"c:\windows\system32\conhost.exe".into(), 9.),
        ];
        let usage = assign(&apps, &programs, &counts);
        assert_eq!(usage.len(), 2);
        assert_eq!(usage[&apps[0].target], 5.);
        assert_eq!(usage[&apps[2].target], 2.);
    }

    #[test]
    fn asks_the_index_only_for_words() {
        assert_eq!(query(&["'; --".into()], 5), None);
        let sql = query(&["My re'port\"".into(), "ьн".into()], 5).unwrap();
        assert!(
            sql.contains(r#"'"my*" AND "re*" AND "port*"') OR CONTAINS"#),
            "{sql}"
        );
    }
}
