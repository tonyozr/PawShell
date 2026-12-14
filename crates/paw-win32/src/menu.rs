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
    top_level(menu)
        .into_iter()
        .map(|(_, label)| label)
        .collect()
}

/// Positions and labels of the text items of the menu bar (MDI puts a bitmap
/// item for the child's system menu first; it is skipped).
fn top_level(menu: HMENU) -> Vec<(u32, String)> {
    let count = unsafe { GetMenuItemCount(Some(menu)) }.max(0) as u32;
    (0..count)
        .filter_map(|i| {
            let (label, _) = split_label(&item_text(menu, i));
            (!label.is_empty()).then_some((i, label))
        })
        .collect()
}

pub fn items(window: HWND, index: usize) -> MenuOpen {
    let Some(menu) = menu_of(window) else {
        return MenuOpen::Nothing;
    };
    let Some(&(position, _)) = top_level(menu).get(index) else {
        return MenuOpen::Nothing;
    };
    unsafe {
        let submenu = GetSubMenu(menu, position as i32);
        if submenu.is_invalid() {
            // A top-level command without a submenu.
            post_command(window, GetMenuItemID(menu, position as i32) as u64);
            return MenuOpen::Invoked;
        }
        send(window, WM_INITMENU, WPARAM(menu.0 as usize), LPARAM(0));
        let items = read(window, submenu, position, 0);
        send(
            window,
            WM_UNINITMENUPOPUP,
            WPARAM(submenu.0 as usize),
            LPARAM(0),
        );
        MenuOpen::Items(items)
    }
}

/// Every command of every menu, for search. Top-level commands (menu bar
/// items without a submenu) are listed, not run.
pub fn search_entries(window: HWND) -> Vec<MenuSearchEntry> {
    let Some(menu) = menu_of(window) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    send(window, WM_INITMENU, WPARAM(menu.0 as usize), LPARAM(0));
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
    out
}

/// The whole menu bar: each title as a submenu (or a command, for a
/// title without one; listed, not run).
pub fn all(window: HWND) -> Vec<MenuItem> {
    let Some(menu) = menu_of(window) else {
        return Vec::new();
    };
    send(window, WM_INITMENU, WPARAM(menu.0 as usize), LPARAM(0));
    top_level(menu)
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
        .collect()
}

pub fn invoke(window: HWND, command: u64) {
    post_command(window, command);
}

fn read(window: HWND, menu: HMENU, position: u32, depth: usize) -> Vec<MenuItem> {
    read_with(Some(window), menu, position, depth, &|_| true)
}

/// A menu's items without asking anyone to update them first, keeping
/// the commands whose id `keep` accepts.
pub(crate) fn read_items(menu: HMENU, depth: usize, keep: &dyn Fn(u32) -> bool) -> Vec<MenuItem> {
    read_with(None, menu, 0, depth, keep)
}

fn read_with(
    window: Option<HWND>,
    menu: HMENU,
    position: u32,
    depth: usize,
    keep: &dyn Fn(u32) -> bool,
) -> Vec<MenuItem> {
    // Let the app update checkmarks and enabled states first.
    if let Some(window) = window {
        send(
            window,
            WM_INITMENUPOPUP,
            WPARAM(menu.0 as usize),
            LPARAM(position as isize),
        );
    }
    let count = unsafe { GetMenuItemCount(Some(menu)) }.max(0) as u32;
    let mut items = Vec::new();
    for i in 0..count {
        let mut info = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU,
            ..Default::default()
        };
        if unsafe { GetMenuItemInfoW(menu, i, true, &mut info) }.is_err() {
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
            let children = read_with(window, info.hSubMenu, i, depth + 1, keep);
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
    let menu = unsafe { GetMenu(window) };
    (!menu.is_invalid() && unsafe { IsMenu(menu) }.as_bool()).then_some(menu)
}

fn send(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) {
    unsafe {
        let _ = SendMessageTimeoutW(window, msg, wparam, lparam, SMTO_ABORTIFHUNG, 250, None);
    }
}

fn post_command(window: HWND, id: u64) {
    unsafe {
        let _ = PostMessageW(
            Some(window),
            WM_COMMAND,
            WPARAM(id as usize & 0xffff),
            LPARAM(0),
        );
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
