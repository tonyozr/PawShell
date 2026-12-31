//! What an app offers besides its menu bar, for the menus the shell adds:
//!
//! - its window ("system") menu, the one under the title bar icon: apps add
//!   their own commands there (Chrome: "New tab", "Task manager"...);
//! - its jump list, the menu of its taskbar button: tasks ("New window")
//!   and categories of recent items, which the app hands to Windows and
//!   Windows keeps in `Recent\CustomDestinations`;
//! - its executable's version resource: description, version, publisher.
//!
//! Commands from here are told apart from the app's own menu ids (16 bits)
//! by a tag in the high byte, and go through `WindowBackend::invoke_menu`.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use paw_core::{AppInfo, MenuExtras, MenuItem, MenuItemKind};
use windows::Win32::Foundation::{HWND, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, IPersistStream, IStream, STREAM_SEEK_CUR, STREAM_SEEK_SET,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{IShellLinkW, SHCreateMemStream, SHLoadIndirectString, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{GUID, HSTRING, Interface, PCWSTR};

const TAG_SHIFT: u32 = 56;
const TAG_SYSTEM: u64 = 1;
const TAG_TASK: u64 = 2;

/// System menu commands everyone has: the Window menu shows them its own
/// way (Minimize, Zoom...), so only the others are listed.
const STANDARD: &[u32] = &[
    SC_RESTORE,
    SC_MOVE,
    SC_SIZE,
    SC_MINIMIZE,
    SC_MAXIMIZE,
    SC_CLOSE,
    SC_KEYMENU,
    SC_MOUSEMENU,
    SC_NEXTWINDOW,
    SC_PREVWINDOW,
    SC_TASKLIST,
    0xF140,
    SC_HOTKEY,
    SC_DEFAULT,
    SC_MONITORPOWER,
    SC_CONTEXTHELP,
    SC_VSCROLL,
    SC_HSCROLL,
    SC_ARRANGE,
];

/// The jump-list links behind the task commands last listed.
static TASKS: Mutex<Vec<Link>> = Mutex::new(Vec::new());

/// A shortcut from a jump list.
#[derive(Clone, Debug)]
pub struct Link {
    pub title: String,
    /// A program, or a Store app's id.
    path: PathBuf,
    arguments: String,
    directory: String,
}

pub fn extras(window: HWND, exe: Option<&Path>) -> MenuExtras {
    let (tasks, recent) = (exe.map(|exe| jump_list(window, exe))).unwrap_or_default();
    MenuExtras {
        window_commands: system_commands(window),
        tasks,
        recent,
        info: exe.map(app_info).unwrap_or_default(),
    }
}

/// Runs a command from [`extras`]; false if `command` is not one.
pub fn invoke(window: HWND, command: u64) -> bool {
    let id = command & ((1 << TAG_SHIFT) - 1);
    match command >> TAG_SHIFT {
        TAG_SYSTEM => unsafe {
            let _ = PostMessageW(Some(window), WM_SYSCOMMAND, WPARAM(id as usize), LPARAM(0));
            true
        },
        TAG_TASK => {
            let link = TASKS
                .lock()
                .ok()
                .and_then(|tasks| tasks.get(id as usize).cloned());
            if let Some(link) = link {
                std::thread::spawn(move || run(&link));
            }
            true
        }
        _ => false,
    }
}

// --- The window menu -------------------------------------------------------

fn system_commands(window: HWND) -> Vec<MenuItem> {
    unsafe {
        let menu = GetSystemMenu(window, false);
        if menu.is_invalid() {
            return Vec::new();
        }
        // As when the menu opens: the app updates it (lParam's high word
        // says it is the window menu).
        let _ = SendMessageTimeoutW(
            window,
            WM_INITMENUPOPUP,
            WPARAM(menu.0 as usize),
            LPARAM(1 << 16),
            SMTO_ABORTIFHUNG,
            250,
            None,
        );
        let mut items = crate::menu::read_items(menu, 0, &|id| !STANDARD.contains(&(id & 0xFFF0)));
        retag(&mut items, TAG_SYSTEM);
        items
    }
}

fn retag(items: &mut [MenuItem], tag: u64) {
    for item in items {
        match &mut item.kind {
            MenuItemKind::Command(id) => *id |= tag << TAG_SHIFT,
            MenuItemKind::Submenu(children) => retag(children, tag),
            MenuItemKind::Separator => {}
        }
    }
}

// --- The jump list ---------------------------------------------------------

/// Tasks and categories of an app's jump list.
fn jump_list(window: HWND, exe: &Path) -> (Vec<MenuItem>, Vec<MenuItem>) {
    let mut all = Vec::new();
    let mut tasks = Vec::new();
    let mut recent = Vec::new();
    for (name, links) in categories(Some(window), Some(exe)) {
        let items: Vec<MenuItem> = links
            .into_iter()
            .map(|link| {
                let id = all.len() as u64 | (TAG_TASK << TAG_SHIFT);
                let item = MenuItem::command(link.title.clone(), id);
                all.push(link);
                item
            })
            .collect();
        match name {
            None => tasks.extend(items),
            Some(name) if !items.is_empty() => recent.push(MenuItem::submenu(name, items)),
            Some(_) => {}
        }
    }
    if let Ok(mut slot) = TASKS.lock() {
        *slot = all;
    }
    (tasks, recent)
}

/// What an app offers to do from its icon: the tasks of its jump list, no
/// recent items. `target`: a program or an Apps folder entry. Reads files
/// and asks the shell: not for the UI thread.
pub fn tasks(window: Option<u64>, target: Option<&Path>) -> Vec<Link> {
    /// As many as the taskbar shows.
    const MOST: usize = 10;
    let window = window.map(|w| HWND(w as *mut _));
    (categories(window, target).into_iter())
        .filter(|(name, _)| name.is_none())
        .flat_map(|(_, links)| links)
        .take(MOST)
        .collect()
}

type Categories = Vec<(Option<String>, Vec<Link>)>;

fn categories(window: Option<HWND>, target: Option<&Path>) -> Categories {
    let Some(folder) = std::env::var_os("APPDATA")
        .map(|a| PathBuf::from(a).join("Microsoft\\Windows\\Recent\\CustomDestinations"))
    else {
        return Vec::new();
    };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let read = |id: &String| {
        let file = folder.join(format!("{:x}.customDestinations-ms", id_hash(id)));
        Some(parse_custom_destinations(&std::fs::read(file).ok()?))
    };
    // The app has an id: what is under others is not its.
    let mut ids: Vec<String> = window.map(ids_of_window).unwrap_or_default();
    ids.extend((target.and_then(crate::apps::folder_id)).map(str::to_string));
    if !ids.is_empty() {
        return ids.iter().find_map(read).unwrap_or_default();
    }
    let Some(exe) = target else {
        return Vec::new();
    };
    if let Some(found) = crate::apps::ids_of_program(exe).iter().find_map(read) {
        return found;
    }
    // By what its links start, unless there are several: Chrome has one for
    // each profile, and which is meant is not known.
    let mut found = (std::fs::read_dir(folder).into_iter().flatten().flatten())
        .filter_map(|entry| {
            Some(parse_custom_destinations(
                &std::fs::read(entry.path()).ok()?,
            ))
        })
        .filter(|list| {
            let mut links = list.iter().flat_map(|(_, links)| links);
            links.any(|link| same_file(&link.path, exe))
        });
    match (found.next(), found.next()) {
        (Some(only), None) => only,
        _ => Vec::new(),
    }
}

/// The AppUserModelIDs of a window: its own, and its package's.
fn ids_of_window(window: HWND) -> Vec<String> {
    let own = crate::system::window_property(window, &PKEY_AppUserModel_ID);
    let host = crate::process::window_pid(window);
    let pid = crate::process::image_path(host).map_or(host, |path| {
        crate::process::effective_pid(window, host, &path)
    });
    own.into_iter()
        .chain(crate::process::app_user_model_id(pid))
        .collect()
}

/// What Windows names an app's jump list after: a CRC-64 of its id in
/// capitals.
fn id_hash(id: &str) -> u64 {
    const POLYNOMIAL: u64 = 0x92C6_4265_D321_39A4;
    let bytes = id.to_uppercase();
    (bytes.encode_utf16().flat_map(u16::to_le_bytes)).fold(u64::MAX, |crc, byte| {
        (0..8).fold(crc ^ u64::from(byte), |crc, _| {
            (crc >> 1) ^ if crc & 1 == 1 { POLYNOMIAL } else { 0 }
        })
    })
}

fn same_file(a: &Path, b: &Path) -> bool {
    a.as_os_str()
        .to_string_lossy()
        .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
}

/// A `.customDestinations-ms` file: categories (`None` is the tasks),
/// each with its links. Layout: version, category count, reserved; then
/// per category a type (0: named, 1: known, 2: tasks), its name or id, an
/// entry count, entries (a CLSID, then the object), and a footer.
fn parse_custom_destinations(data: &[u8]) -> Vec<(Option<String>, Vec<Link>)> {
    let mut out = Vec::new();
    let Some(stream) = (unsafe { SHCreateMemStream(Some(data)) }) else {
        return out;
    };
    let mut reader = Reader {
        data,
        stream: &stream,
        at: 12,
    };
    let Some(count) = reader.u32_at(4) else {
        return out;
    };
    for _ in 0..count.min(64) {
        let Some(kind) = reader.u32() else { break };
        let name = match kind {
            0 => {
                let Some(length) = reader.u16() else { break };
                let Some(name) = reader.utf16(length as usize) else {
                    break;
                };
                Some(indirect(&name))
            }
            // Known categories (frequent, recent) live elsewhere.
            1 => {
                let _ = reader.u32();
                continue_footer(&mut reader);
                continue;
            }
            2 => None,
            _ => break,
        };
        let Some(entries) = reader.u32() else { break };
        let mut links = Vec::new();
        let mut ok = true;
        for _ in 0..entries.min(256) {
            match reader.link() {
                Some(Some(link)) => links.push(link),
                Some(None) => {}
                None => {
                    ok = false;
                    break;
                }
            }
        }
        out.push((name, links));
        if !ok || !continue_footer(&mut reader) {
            break;
        }
    }
    out
}

/// Skips a category's footer (0xBABFFBAB).
fn continue_footer(reader: &mut Reader) -> bool {
    reader.u32() == Some(0xBABF_FBAB)
}

struct Reader<'a> {
    data: &'a [u8],
    stream: &'a IStream,
    at: usize,
}

impl Reader<'_> {
    fn u32_at(&self, at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(
            self.data.get(at..at + 4)?.try_into().ok()?,
        ))
    }

    fn u32(&mut self) -> Option<u32> {
        let value = self.u32_at(self.at)?;
        self.at += 4;
        Some(value)
    }

    fn u16(&mut self) -> Option<u16> {
        let value = u16::from_le_bytes(self.data.get(self.at..self.at + 2)?.try_into().ok()?);
        self.at += 2;
        Some(value)
    }

    fn utf16(&mut self, chars: usize) -> Option<String> {
        let bytes = self.data.get(self.at..self.at + chars * 2)?;
        self.at += chars * 2;
        let wide: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        Some(String::from_utf16_lossy(&wide))
    }

    /// One entry: `Some(None)` for an entry that is not a shortcut (a
    /// separator, a shell item), `None` if the data cannot be read on.
    fn link(&mut self) -> Option<Option<Link>> {
        let clsid = GUID::from_u128(u128::from_be_bytes({
            let raw = self.data.get(self.at..self.at + 16)?;
            // GUIDs are stored with their first three fields little-endian.
            let mut b = [0u8; 16];
            b[0..4].copy_from_slice(&[raw[3], raw[2], raw[1], raw[0]]);
            b[4..6].copy_from_slice(&[raw[5], raw[4]]);
            b[6..8].copy_from_slice(&[raw[7], raw[6]]);
            b[8..16].copy_from_slice(&raw[8..16]);
            b
        }));
        self.at += 16;
        if clsid != ShellLink {
            return None;
        }
        unsafe {
            self.stream
                .Seek(self.at as i64, STREAM_SEEK_SET, None)
                .ok()?;
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
            link.cast::<IPersistStream>().ok()?.Load(self.stream).ok()?;
            let mut position = 0u64;
            self.stream
                .Seek(0, STREAM_SEEK_CUR, Some(&mut position))
                .ok()?;
            self.at = position as usize;
            Some(read_link(&link))
        }
    }
}

/// PKEY_Title, where jump list tasks keep their label.
const PKEY_TITLE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9),
    pid: 2,
};

/// `System.Link.Arguments`
const PKEY_LINK_ARGUMENTS: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x436f2667_14e2_4feb_b30a_146c53b5b674),
    pid: 100,
};

unsafe fn read_link(link: &IShellLinkW) -> Option<Link> {
    unsafe {
        let mut path = [0u16; 1024];
        link.GetPath(&mut path, std::ptr::null_mut(), 0).ok()?;
        let path = PathBuf::from(crate::from_wide(&path));
        let mut arguments = [0u16; 2048];
        let _ = link.GetArguments(&mut arguments);
        let mut directory = [0u16; 1024];
        let _ = link.GetWorkingDirectory(&mut directory);
        let mut arguments = crate::from_wide(&arguments);
        let store = link.cast::<IPropertyStore>().ok();
        let property = |key: &PROPERTYKEY| {
            let value = store.as_ref()?.GetValue(key).ok()?;
            let text =
                windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc(&value)
                    .ok()?;
            let string = text.to_string().ok();
            CoTaskMemFree(Some(text.0 as *const _));
            string.filter(|t| !t.is_empty())
        };
        // A Store app's: the path is made of its id, and leads nowhere.
        let path = match property(&PKEY_AppUserModel_ID) {
            Some(id) if path.file_name().is_some_and(|name| name == id.as_str()) => {
                arguments = property(&PKEY_LINK_ARGUMENTS).unwrap_or(arguments);
                id.into()
            }
            _ => path,
        };
        let title = property(&PKEY_TITLE).map(|t| indirect(&t)).or_else(|| {
            let mut description = [0u16; 512];
            link.GetDescription(&mut description).ok()?;
            Some(crate::from_wide(&description)).filter(|d| !d.is_empty())
        })?;
        // Separators are links without a target.
        (!path.as_os_str().is_empty()).then_some(Link {
            title,
            path,
            arguments,
            directory: crate::from_wide(&directory),
        })
    }
}

/// "@C:\app.exe,-123" (or "ms-resource:...") to the text it names.
fn indirect(text: &str) -> String {
    if !text.starts_with('@') {
        return text.to_string();
    }
    let mut out = [0u16; 512];
    match unsafe { SHLoadIndirectString(&HSTRING::from(text), &mut out, None) } {
        Ok(()) => crate::from_wide(&out),
        Err(_) => text.to_string(),
    }
}

/// Does what a task says. Not for the UI thread.
pub fn run(link: &Link) {
    let id = link.path.to_string_lossy();
    if id.contains('!') && !link.path.is_absolute() {
        if let Err(err) = crate::system::activate(&id, &link.arguments) {
            log::warn!("jump list task {:?}: {err}", link.title);
        }
        return;
    }
    use windows::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, ShellExecuteExW};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let file = HSTRING::from(link.path.as_path());
    let params = HSTRING::from(link.arguments.as_str());
    let directory = HSTRING::from(link.directory.as_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        lpDirectory: if link.directory.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(directory.as_ptr())
        },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    if let Err(err) = unsafe { ShellExecuteExW(&mut info) } {
        log::warn!("jump list task {:?}: {err}", link.title);
    }
}

// --- The version resource --------------------------------------------------

pub fn app_info(exe: &Path) -> AppInfo {
    use windows::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };
    let mut info = AppInfo {
        path: Some(exe.to_path_buf()),
        ..Default::default()
    };
    let name = HSTRING::from(exe);
    unsafe {
        let size = GetFileVersionInfoSizeW(&name, None);
        if size == 0 {
            return info;
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoW(&name, None, size, data.as_mut_ptr() as *mut _).is_err() {
            return info;
        }
        // The first language listed, else US English / Unicode.
        let mut pointer = std::ptr::null_mut();
        let mut length = 0u32;
        let language = if VerQueryValueW(
            data.as_ptr() as *const _,
            &HSTRING::from("\\VarFileInfo\\Translation"),
            &mut pointer,
            &mut length,
        )
        .as_bool()
            && length >= 4
        {
            let pair = std::slice::from_raw_parts(pointer as *const u16, 2);
            format!("{:04x}{:04x}", pair[0], pair[1])
        } else {
            "040904b0".to_string()
        };
        let value = |name: &str| -> Option<String> {
            let mut pointer = std::ptr::null_mut();
            let mut length = 0u32;
            VerQueryValueW(
                data.as_ptr() as *const _,
                &HSTRING::from(format!("\\StringFileInfo\\{language}\\{name}")),
                &mut pointer,
                &mut length,
            )
            .as_bool()
            .then(|| {
                let text = std::slice::from_raw_parts(pointer as *const u16, length as usize);
                crate::from_wide(text).trim().to_string()
            })
            .filter(|t| !t.is_empty())
        };
        info.description = value("FileDescription");
        info.version = value("ProductVersion").or_else(|| value("FileVersion"));
        info.publisher = value("CompanyName");
        info.copyright = value("LegalCopyright");
    }
    info
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_jump_lists_as_windows_does() {
        assert_eq!(super::id_hash("Chrome"), 0x5d69_6d52_1de2_38c3);
        let store = "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App";
        assert_eq!(super::id_hash(store), 0x16f2_f004_2ddb_e0e8);
    }
}
