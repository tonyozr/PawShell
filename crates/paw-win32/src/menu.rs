//! Global menu for classic Win32 applications.
//!
//! Apps that use a standard menu bar (`SetMenu`) expose it through
//! `GetMenu`. We read its structure (after letting the app refresh it with
//! `WM_INITMENU`/`WM_INITMENUPOPUP`, exactly as when its own menu opens), the
//! shell draws it, and the chosen command is posted back as `WM_COMMAND`.
//!
//! Apps drawing their own menus (Office ribbons, Chromium, WinUI) have no
//! HMENU; supporting them needs UI Automation and is left for later.

use paw_core::menu::collect_search_entries;
use paw_core::{MenuItem, MenuItemKind, MenuOpen, MenuSearchEntry};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PWSTR;

/// Submenus deeper than this are not read.
const MAX_DEPTH: usize = 5;

pub fn titles(window: HWND) -> Vec<String> {
    let Some(menu) = menu_of(window) else {
        return Vec::new();
    };
    let titles: Vec<_> = top_level(menu)
        .into_iter()
        .map(|(_, label)| label)
        .collect();
    if titles.is_empty() {
        crate::detached_menu::fail(window);
    }
    titles
}

/// Be stricter when hiding a native bar than when merely mirroring it.
/// Dynamic submenus can start empty. The root must have readable titles.
pub(crate) fn supported(menu: HMENU, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    unsafe {
        let mut style = MENUINFO {
            cbSize: size_of::<MENUINFO>() as u32,
            fMask: MIM_STYLE,
            ..Default::default()
        };
        if GetMenuInfo(menu, &mut style).is_err() || style.dwStyle.contains(MNS_NOTIFYBYPOS) {
            return false;
        }
        let count = GetMenuItemCount(Some(menu));
        if count < 0 || (depth == 0 && count == 0) {
            return false;
        }
        (0..count as u32).all(|i| {
            let mut item = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE | MIIM_ID | MIIM_SUBMENU,
                ..Default::default()
            };
            if GetMenuItemInfoW(menu, i, true, &mut item).is_err() {
                return false;
            }
            if item.fType.contains(MFT_SEPARATOR) {
                return depth != 0;
            }
            if item.fType.contains(MFT_OWNERDRAW)
                || item.fType.contains(MFT_BITMAP)
                || split_label(&item_text(menu, i)).0.is_empty()
            {
                return false;
            }
            if item.hSubMenu.is_invalid() {
                item.wID <= u16::MAX as u32
            } else {
                supported(item.hSubMenu, depth + 1)
            }
        })
    }
}

/// Positions and labels of the text items of the menu bar (MDI puts a bitmap
/// item for the child's system menu first; it is skipped).
pub(crate) fn top_level(menu: HMENU) -> Vec<(u32, String)> {
    let count = unsafe { GetMenuItemCount(Some(menu)) }.max(0) as u32;
    (0..count)
        .filter_map(|i| {
            let (label, _) = split_label(&item_text(menu, i));
            (!label.is_empty()).then_some((i, label))
        })
        .collect()
}

pub fn items(window: HWND, index: usize) -> MenuOpen {
    open_title(window, index).unwrap_or_else(|| {
        crate::detached_menu::fail(window);
        MenuOpen::Nothing
    })
}

fn open_title(window: HWND, index: usize) -> Option<MenuOpen> {
    let menu = menu_of(window)?;
    let titles = top_level(menu);
    if !crate::detached_menu::begin_popup(window, &titles) {
        return None;
    }
    let position = titles.get(index)?.0;
    unsafe {
        if GetSubMenu(menu, position as i32).is_invalid() {
            // A top-level command without a submenu. Never replay a command.
            post_command(window, GetMenuItemID(menu, position as i32) as u64);
            return Some(MenuOpen::Invoked);
        }
        if !send(window, WM_INITMENU, WPARAM(menu.0 as usize), LPARAM(0)) {
            return None;
        }
        // WM_INITMENU may rebuild the bar. If a later callback replaces
        // the popup too, read its replacement once, never stale commands.
        for _ in 0..2 {
            let root = menu_of(window)?;
            if top_level(root) != titles {
                return None;
            }
            let popup = GetSubMenu(root, position as i32);
            if popup.is_invalid() {
                return None;
            }
            let current =
                || menu_of(window) == Some(root) && GetSubMenu(root, position as i32) == popup;
            if !init_popup(window, popup, position) {
                return None;
            }
            if !current() {
                continue;
            }
            let items = read_with(Some(window), popup, 0, &|_| true);
            crate::detached_menu::check_popup(window, popup);
            if !current() {
                continue;
            }
            if !send(
                window,
                WM_UNINITMENUPOPUP,
                WPARAM(popup.0 as usize),
                LPARAM(0),
            ) {
                return None;
            }
            if !current() {
                continue;
            }
            if items.is_empty() || top_level(root) != titles {
                return None;
            }
            crate::detached_menu::finish_popup(window, root);
            return Some(MenuOpen::Items(items));
        }
    }
    None
}

/// Every command of every menu, for search. Top-level commands (menu bar
/// items without a submenu) are listed, not run.
pub fn search_entries(window: HWND) -> Vec<MenuSearchEntry> {
    let Some(menu) = menu_of(window) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if !send(window, WM_INITMENU, WPARAM(menu.0 as usize), LPARAM(0)) {
        return Vec::new();
    }
    let Some(menu) = menu_of(window) else {
        return Vec::new();
    };
    for (position, title) in top_level(menu) {
        unsafe {
            let submenu = GetSubMenu(menu, position as i32);
            if submenu.is_invalid() {
                out.push(MenuSearchEntry {
                    label: title,
                    path: Vec::new(),
                    shortcut: None,
                    enabled: true,
                    command: GetMenuItemID(menu, position as i32) as u64,
                });
                continue;
            }
            let items = read(window, submenu, position, 0);
            send(
                window,
                WM_UNINITMENUPOPUP,
                WPARAM(submenu.0 as usize),
                LPARAM(0),
            );
            collect_search_entries(&items, &mut vec![title], &mut out);
        }
    }
    if out.is_empty() {
        crate::detached_menu::fail(window);
    }
    out
}

/// The whole menu bar: each title as a submenu (or a command, for a
/// title without one; listed, not run).
pub fn all(window: HWND) -> Vec<MenuItem> {
    let Some(menu) = menu_of(window) else {
        return Vec::new();
    };
    if !send(window, WM_INITMENU, WPARAM(menu.0 as usize), LPARAM(0)) {
        return Vec::new();
    }
    let Some(menu) = menu_of(window) else {
        return Vec::new();
    };
    let result: Vec<_> = top_level(menu)
        .into_iter()
        .map(|(position, title)| unsafe {
            let submenu = GetSubMenu(menu, position as i32);
            if submenu.is_invalid() {
                return MenuItem::command(title, GetMenuItemID(menu, position as i32) as u64);
            }
            let items = read(window, submenu, position, 0);
            send(
                window,
                WM_UNINITMENUPOPUP,
                WPARAM(submenu.0 as usize),
                LPARAM(0),
            );
            MenuItem::submenu(title, items)
        })
        .collect();
    if result.is_empty() {
        crate::detached_menu::fail(window);
    }
    result
}

pub fn invoke(window: HWND, command: u64) {
    post_command(window, command);
}

fn read(window: HWND, menu: HMENU, position: u32, depth: usize) -> Vec<MenuItem> {
    if !init_popup(window, menu, position) {
        return Vec::new();
    }
    let items = read_with(Some(window), menu, depth, &|_| true);
    crate::detached_menu::check_popup(window, menu);
    items
}

/// A menu's items without asking anyone to update them first, keeping
/// the commands whose id `keep` accepts.
pub(crate) fn read_items(menu: HMENU, depth: usize, keep: &dyn Fn(u32) -> bool) -> Vec<MenuItem> {
    read_with(None, menu, depth, keep)
}

fn init_popup(window: HWND, menu: HMENU, position: u32) -> bool {
    send(
        window,
        WM_INITMENUPOPUP,
        WPARAM(menu.0 as usize),
        LPARAM(position as isize),
    )
}

fn read_with(
    window: Option<HWND>,
    menu: HMENU,
    depth: usize,
    keep: &dyn Fn(u32) -> bool,
) -> Vec<MenuItem> {
    let count = unsafe { GetMenuItemCount(Some(menu)) }.max(0) as u32;
    let mut items = Vec::new();
    for i in 0..count {
        let mut info = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU,
            ..Default::default()
        };
        if unsafe { GetMenuItemInfoW(menu, i, true, &mut info) }.is_err() {
            if let Some(window) = window {
                crate::detached_menu::fail(window);
            }
            continue;
        }
        if info.fType.contains(MFT_SEPARATOR) {
            // No leading or doubled separators.
            if items
                .last()
                .is_some_and(|it: &MenuItem| !matches!(it.kind, MenuItemKind::Separator))
            {
                items.push(MenuItem::separator());
            }
            continue;
        }
        let (label, shortcut) = split_label(&item_text(menu, i));
        if label.is_empty() {
            continue; // owner-drawn or bitmap items: nothing we can show
        }
        let kind = if !info.hSubMenu.is_invalid() && depth < MAX_DEPTH {
            if window.is_some_and(|w| !init_popup(w, info.hSubMenu, i)) {
                continue;
            }
            let children = read_with(window, info.hSubMenu, depth + 1, keep);
            if children.is_empty() {
                continue;
            }
            MenuItemKind::Submenu(children)
        } else if keep(info.wID) {
            MenuItemKind::Command(info.wID as u64)
        } else {
            continue;
        };
        items.push(MenuItem {
            label,
            shortcut,
            enabled: !(info.fState.contains(MFS_DISABLED) || info.fState.contains(MFS_GRAYED)),
            checked: info.fState.contains(MFS_CHECKED),
            kind,
            icon: None,
            alternate: None,
            hold: false,
        });
    }
    if matches!(items.last().map(|i| &i.kind), Some(MenuItemKind::Separator)) {
        items.pop();
    }
    items
}

fn item_text(menu: HMENU, position: u32) -> String {
    let mut buf = [0u16; 512];
    let mut info = MENUITEMINFOW {
        cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_STRING,
        dwTypeData: PWSTR(buf.as_mut_ptr()),
        cch: buf.len() as u32 - 1,
        ..Default::default()
    };
    if unsafe { GetMenuItemInfoW(menu, position, true, &mut info) }.is_err() {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..info.cch as usize])
}

fn menu_of(window: HWND) -> Option<HMENU> {
    crate::detached_menu::resolve(window)
}

fn send(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
    unsafe {
        if SendMessageTimeoutW(window, msg, wparam, lparam, SMTO_ABORTIFHUNG, 250, None).0 == 0 {
            crate::detached_menu::fail(window);
            return false;
        }
    }
    true
}

fn post_command(window: HWND, id: u64) {
    unsafe {
        if !crate::detached_menu::can_post(window) {
            return;
        }
        if PostMessageW(
            Some(window),
            WM_COMMAND,
            WPARAM(id as usize & 0xffff),
            LPARAM(0),
        )
        .is_err()
        {
            crate::detached_menu::fail(window);
        }
    }
}

/// "&Save\tCtrl+S" -> ("Save", Some("Ctrl+S")); "&&" stays a literal "&".
fn split_label(raw: &str) -> (String, Option<String>) {
    let mut parts = raw.splitn(2, '\t');
    let label = parts.next().unwrap_or_default();
    let shortcut = parts
        .next()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                out.push('&');
                chars.next();
            }
        } else {
            out.push(c);
        }
    }
    (out.trim().to_string(), shortcut)
}

#[cfg(test)]
mod tests {
    use super::split_label;

    #[test]
    fn labels() {
        assert_eq!(split_label("&File"), ("File".into(), None));
        assert_eq!(
            split_label("&Save\tCtrl+S"),
            ("Save".into(), Some("Ctrl+S".into()))
        );
        assert_eq!(split_label("Fish && &Chips"), ("Fish & Chips".into(), None));
    }
}
