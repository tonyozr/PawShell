//! File-name operations for direct children of the desktop.
use super::{Files, ShellState, menu, theme};
use gpui::{prelude::*, *};
use std::path::{Path, PathBuf};

fn valid(name: &str) -> bool {
    !name.trim().is_empty()
        && !matches!(name, "." | "..")
        && !name
            .chars()
            .any(|c| c.is_control() || c == '/' || (cfg!(windows) && r#"\:*?"<>|"#.contains(c)))
        && !(cfg!(windows) && name.ends_with(['.', ' ']))
}

// Never replace an unrelated file, including a dangling symlink.
pub(super) fn rename(source: &Path, dest: &Path) -> std::io::Result<()> {
    if source.as_os_str() == dest.as_os_str() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        use windows::{Win32::Storage::FileSystem::MoveFileW, core::HSTRING};
        // Both HSTRINGs own their NUL-terminated buffers for the call.
        unsafe {
            MoveFileW(
                &HSTRING::from(source.as_os_str()),
                &HSTRING::from(dest.as_os_str()),
            )
        }
        .map_err(|e| std::io::Error::other(e.message()))
    }
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, source, CWD, dest, RenameFlags::NOREPLACE).map_err(Into::into)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        if dest.symlink_metadata().is_ok() {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        let status = std::process::Command::new("mv")
            .arg("-n")
            .arg(source)
            .arg(dest)
            .status()?;
        if status.success() && source.symlink_metadata().is_err() {
            Ok(())
        } else {
            Err(std::io::Error::other("Could not rename this item"))
        }
    }
}

fn set_hidden_flag(path: &Path, hidden: bool) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::{
            Win32::Storage::FileSystem::{
                FILE_ATTRIBUTE_HIDDEN, FILE_FLAGS_AND_ATTRIBUTES, SetFileAttributesW,
            },
            core::HSTRING,
        };
        let old = path.symlink_metadata()?.file_attributes();
        let flags = if hidden {
            old | FILE_ATTRIBUTE_HIDDEN.0
        } else {
            old & !FILE_ATTRIBUTE_HIDDEN.0
        };
        if flags == old {
            return Ok(());
        }
        let flags = if flags == 0 {
            windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL.0
        } else {
            flags
        };
        // The path buffer remains alive until the call returns.
        unsafe {
            SetFileAttributesW(
                &HSTRING::from(path.as_os_str()),
                FILE_FLAGS_AND_ATTRIBUTES(flags),
            )
        }
        .map_err(|e| std::io::Error::other(e.message()))
    }
    #[cfg(target_os = "freebsd")]
    {
        use std::os::{freebsd::fs::MetadataExt, unix::ffi::OsStrExt};
        let flags = libc::c_ulong::from(path.symlink_metadata()?.st_flags());
        let flags = if hidden {
            flags | libc::UF_HIDDEN
        } else {
            flags & !libc::UF_HIDDEN
        };
        let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: name is NUL-terminated and lives through the call.
        // Match symlink_metadata: set the flag on the link itself.
        if unsafe { libc::lchflags(name.as_ptr(), flags) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        if hidden {
            paw_core::dot_hidden::hide(path)
        } else {
            paw_core::dot_hidden::unhide(path)
        }
    }
    #[cfg(all(unix, not(any(target_os = "freebsd", target_os = "linux"))))]
    {
        if !hidden {
            return Ok(());
        }
        let mut hidden = std::ffi::OsString::from(".");
        hidden.push(path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?);
        rename(path, &path.with_file_name(hidden))
    }
}

pub(super) fn set_hidden(path: &Path, hidden: bool, state: Entity<ShellState>, cx: &mut App) {
    if let Err(err) = set_hidden_flag(path, hidden) {
        crate::notify::show(
            paw_core::Notification {
                buttons: Vec::new(),
                app: "Desktop Files".into(),
                title: if hidden {
                    "Could not hide item"
                } else {
                    "Could not unhide item"
                }
                .into(),
                body: err.to_string(),
                icon: None,
                target: paw_core::NotificationTarget::None,
            },
            cx,
        );
    } else {
        if let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| n.starts_with('.'))
        {
            state.update(cx, |shell, cx| {
                let names = &mut shell.config.desktop.visible_dotfiles;
                names.retain(|n| n != name);
                if !hidden {
                    names.push(name.to_owned())
                }
                if let Err(err) = shell.config.save() {
                    log::warn!("Desktop Files: {err:#}")
                }
                cx.notify();
            });
            super::start(state, cx);
        } else {
            refresh(cx);
        }
    }
}

pub(super) fn refresh(cx: &mut App) {
    use std::io::Write;
    if let Some(input) = cx
        .global_mut::<Files>()
        .child
        .as_mut()
        .and_then(|c| c.stdin.as_mut())
    {
        let _ = input.write_all(b"\n");
    }
}

struct NameDialog {
    state: Entity<ShellState>,
    source: Option<PathBuf>,
    focus: FocusHandle,
    text: String,
    anchor: usize,
    cursor: usize,
    error: String,
}

pub(super) fn show(source: Option<PathBuf>, state: Entity<ShellState>, cx: &mut App) {
    let title = if source.is_some() {
        "Rename"
    } else {
        "Add Folder"
    };
    let text = source
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "New Folder".into());
    let cursor = if source.as_ref().is_some_and(|p| p.is_file()) {
        Path::new(&text).file_stem().map_or(text.len(), |s| s.len())
    } else {
        text.len()
    };
    let task = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(410.), px(196.)),
                cx,
            ))),
            is_resizable: false,
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title(title);
            window.activate_window();
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                NameDialog {
                    state,
                    source,
                    focus,
                    text,
                    anchor: 0,
                    cursor,
                    error: String::new(),
                }
            })
        },
    );
    cx.spawn(async move |_| {
        if let Err(err) = task.await {
            log::error!("Desktop Files: {err:#}")
        }
    })
    .detach();
}

impl NameDialog {
    fn apply(&self, cx: &mut App) -> anyhow::Result<()> {
        anyhow::ensure!(
            valid(&self.text),
            "Enter a valid name without path separators."
        );
        let desktop = dirs::desktop_dir()
            .or_else(|| dirs::home_dir().map(|h| h.join("Desktop")))
            .ok_or_else(|| anyhow::anyhow!("Desktop folder unavailable"))?;
        let dest = desktop.join(&self.text);
        if let Some(old) = &self.source {
            anyhow::ensure!(super::on_desktop(old), "Only desktop items can be renamed.");
            rename(old, &dest)?;
            self.state.update(cx, |shell, cx| {
                let positions = &mut shell.config.desktop.file_positions;
                if let Some(cell) = positions.remove(old.to_string_lossy().as_ref()) {
                    positions.insert(dest.to_string_lossy().into_owned(), cell);
                    if let Err(err) = shell.config.save() {
                        log::warn!("Desktop Files: {err:#}")
                    }
                    cx.notify();
                }
            });
        } else {
            std::fs::create_dir_all(&desktop)?;
            std::fs::create_dir(&dest)?;
        }
        cx.global_mut::<Files>().selected = Some(dest);
        refresh(cx);
        Ok(())
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.apply(cx) {
            Ok(()) => window.remove_window(),
            Err(err) => {
                self.error = err.to_string();
                cx.notify();
            }
        }
    }

    fn selection(&self) -> std::ops::Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }
    fn insert(&mut self, s: &str) {
        let range = self.selection();
        self.cursor = range.start + s.len();
        self.anchor = self.cursor;
        self.text.replace_range(range, s);
    }
    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        let shortcut = k.modifiers.control || k.modifiers.platform;
        let range = self.selection();
        let prev = self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
        let next = self.cursor
            + self.text[self.cursor..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
        match k.key.as_str() {
            "escape" => return window.remove_window(),
            "enter" | "return" => return self.submit(window, cx),
            "a" if shortcut => {
                self.anchor = 0;
                self.cursor = self.text.len();
            }
            "c" | "x" if shortcut => {
                if !range.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(self.text[range].to_owned()));
                    if k.key == "x" {
                        self.insert("")
                    }
                }
            }
            "v" if shortcut => {
                if let Some(s) = cx.read_from_clipboard().and_then(|v| v.text()) {
                    self.insert(&s)
                }
            }
            "left" | "right" | "home" | "end" => {
                self.cursor = match k.key.as_str() {
                    "home" => 0,
                    "end" => self.text.len(),
                    "left" if !k.modifiers.shift && !range.is_empty() => range.start,
                    "right" if !k.modifiers.shift && !range.is_empty() => range.end,
                    "left" => prev,
                    _ => next,
                };
                if !k.modifiers.shift {
                    self.anchor = self.cursor
                }
            }
            "delete" | "backspace" => {
                if range.is_empty() {
                    self.anchor = if k.key == "delete" { next } else { prev }
                }
                self.insert("");
            }
            _ => {
                if let Some(s) = &k.key_char
                    && (!shortcut || k.modifiers.alt)
                    && !s.chars().any(char::is_control)
                {
                    self.insert(s)
                } else {
                    return;
                }
            }
        }
        self.error.clear();
        cx.notify();
    }
}

impl Render for NameDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = menu::colors(theme::appearance(window));
        let range = self.selection();
        let action = if self.source.is_some() {
            "Rename"
        } else {
            "Create"
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .font_family(theme::ui_font())
            .text_color(p.text)
            .bg(p.background)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .child(div().text_sm().child("Name"))
            .child(
                div()
                    .id("name")
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .cursor_text()
                    .px_2()
                    .h(px(36.))
                    .border_1()
                    .border_color(p.accent)
                    .rounded_md()
                    .child(self.text[..range.start].to_owned())
                    .child(
                        div()
                            .bg(p.accent.opacity(0.35))
                            .child(self.text[range.clone()].to_owned()),
                    )
                    .when(range.is_empty(), |d| {
                        d.child(div().w(px(1.)).h(px(18.)).bg(p.text))
                    })
                    .child(self.text[range.end..].to_owned())
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.focus, cx);
                        this.anchor = 0;
                        this.cursor = this.text.len();
                        cx.notify()
                    })),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0xe35448))
                    .h(px(30.))
                    .child(self.error.clone()),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .id("cancel")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(p.separator)
                            .cursor_pointer()
                            .child("Cancel")
                            .on_click(|_, w, _| w.remove_window()),
                    )
                    .child(
                        div()
                            .id("submit")
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(p.accent)
                            .text_color(rgb(0xffffff))
                            .cursor_pointer()
                            .child(action)
                            .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn name_must_be_one_component() {
        for name in ["", "..", ".", "../other", "a/b", "   "] {
            assert!(!super::valid(name))
        }
        assert!(super::valid("Папка 1"));
    }

    #[test]
    fn rename_refuses_collisions_and_hide_preserves_contents() {
        let dir = std::env::temp_dir().join(format!(
            "paw-names-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let old = dir.join("old.txt");
        let taken = dir.join("taken.txt");
        let new = dir.join("new.txt");
        std::fs::write(&old, b"original").unwrap();
        std::fs::write(&taken, b"other").unwrap();
        assert!(super::rename(&old, &taken).is_err());
        assert_eq!(std::fs::read(&taken).unwrap(), b"other");
        super::rename(&old, &new).unwrap();
        super::set_hidden_flag(&new, true).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            assert_ne!(new.metadata().unwrap().file_attributes() & 2, 0);
            super::set_hidden_flag(&new, false).unwrap();
            assert_eq!(new.metadata().unwrap().file_attributes() & 2, 0);
        }
        #[cfg(target_os = "freebsd")]
        {
            use std::os::freebsd::fs::MetadataExt;
            let flags = libc::c_ulong::from(new.symlink_metadata().unwrap().st_flags());
            assert_ne!(flags & libc::UF_HIDDEN, 0);
            super::set_hidden_flag(&new, false).unwrap();
            assert_eq!(
                libc::c_ulong::from(new.symlink_metadata().unwrap().st_flags()) & libc::UF_HIDDEN,
                0
            );
            assert!(!dir.join(".new.txt").exists());
        }
        #[cfg(target_os = "linux")]
        {
            assert_eq!(std::fs::read(dir.join(".hidden")).unwrap(), b"new.txt\n");
            assert!(!dir.join(".new.txt").exists());
            super::set_hidden_flag(&new, false).unwrap();
            assert!(std::fs::read(dir.join(".hidden")).unwrap().is_empty());
            std::fs::remove_file(dir.join(".hidden")).unwrap();
        }
        #[cfg(all(unix, not(any(target_os = "freebsd", target_os = "linux"))))]
        let new = dir.join(".new.txt");
        assert_eq!(std::fs::read(&new).unwrap(), b"original");
        std::fs::remove_file(new).unwrap();
        std::fs::remove_file(taken).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
