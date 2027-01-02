//! PawShell's own compositor (`pawland`): its windows, over its socket.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use paw_core::gestures::Swipe;
use paw_wayland::Client;
use paw_wayland::ipc::{self, Request, SurfaceOp};

use super::{Action, Desktops, Native, NativeWindow, Rect};
use crate::xsettings::Look;

pub struct Wayland(Arc<Client>, Mutex<Icons>);

/// The icons of apps, by app id, as `_NET_WM_ICON` has them.
type Icons = HashMap<String, Vec<u32>>;

/// The sizes an app's icon is given in.
const ICON_SIZES: [u32; 3] = [32, 64, 128];

/// An installed app's icon: Wayland windows carry none of their own.
fn load_icon(app_id: &str, pid: i32) -> Option<Vec<u32>> {
    let exe = paw_x11::process::program(pid.max(0) as u32);
    let entry = paw_freedesktop::apps::for_window(app_id, exe.as_deref())?;
    let name = entry.icon?;
    let icons = ICON_SIZES.map(|size| paw_freedesktop::icons::load(&[&name], size));
    let mut words = Vec::new();
    for icon in icons.into_iter().flatten() {
        words.extend([icon.width, icon.height]);
        let pixels = icon.bgra.as_chunks::<4>().0;
        words.extend(pixels.iter().map(|p| u32::from_le_bytes(*p)));
    }
    Some(words).filter(|w| !w.is_empty())
}

fn from(r: ipc::Rect) -> Rect {
    Rect {
        x: r.x,
        y: r.y,
        w: r.w.max(0) as u32,
        h: r.h.max(0) as u32,
    }
}

fn to(r: Rect) -> ipc::Rect {
    ipc::Rect::new(r.x, r.y, r.w as i32, r.h as i32)
}

/// WM_CLASS as X clients expect it: "firefox" of "org.mozilla.firefox".
fn class_of(app_id: &str) -> String {
    let reversed = app_id.split('.').count() > 2;
    let last = app_id.rsplit('.').next().filter(|_| reversed);
    last.unwrap_or(app_id).to_string()
}

fn describe(w: &ipc::Window) -> NativeWindow {
    let own = w.pid == std::process::id() as i32;
    NativeWindow {
        // Ours are known by the handle GPUI has: the surface.
        id: if own { w.surface.into() } else { public(w.id) },
        title: w.title.clone(),
        app: class_of(&w.app_id),
        pid: w.pid.max(0) as u32,
        rect: from(if own { w.inside } else { w.rect }),
        minimized: w.minimized,
        takes_focus: true,
        own,
    }
}

/// The shell's desktop or dock.
fn describe_panel(p: &ipc::Panel) -> NativeWindow {
    NativeWindow {
        id: public(p.id),
        title: String::new(),
        app: "pawshell".into(),
        pid: p.pid.max(0) as u32,
        rect: from(p.rect),
        minimized: false,
        takes_focus: false,
        own: false,
    }
}

/// Others' windows are numbered apart from our surfaces.
const OTHERS: u64 = 1 << 40;

fn public(id: u64) -> u64 {
    id | OTHERS
}

impl Wayland {
    pub fn new(client: Arc<Client>) -> Self {
        Self(client, Mutex::default())
    }

    /// The compositor's number of a window, from ours.
    fn find(&self, id: u64) -> Option<u64> {
        if id & OTHERS != 0 {
            return Some(id & !OTHERS);
        }
        let state = self.0.state();
        let pid = std::process::id() as i32;
        let own = |w: &&ipc::Window| w.pid == pid && u64::from(w.surface) == id;
        state.windows.iter().find(own).map(|w| w.id)
    }

    fn panels(&self, kind: ipc::PanelKind) -> Vec<u64> {
        let state = self.0.state();
        let panels = state.panels.iter().filter(|p| p.kind == kind);
        panels.map(|p| public(p.id)).collect()
    }

    fn on(&self, here: bool) -> Vec<NativeWindow> {
        let state = self.0.state();
        let windows = state.windows.iter();
        windows
            .filter(|w| (w.desktop == state.desktop) == here)
            .map(describe)
            .collect()
    }
}

impl Native for Wayland {
    fn screen(&self) -> Rect {
        let state = self.0.state();
        let outputs = || state.outputs.iter().map(|o| o.rect);
        let edge = |v: Option<i32>, none: i32| v.unwrap_or(none);
        let x = edge(outputs().map(|r| r.x).min(), 0);
        let y = edge(outputs().map(|r| r.y).min(), 0);
        let right = edge(outputs().map(|r| r.x + r.w).max(), 1920);
        let bottom = edge(outputs().map(|r| r.y + r.h).max(), 1080);
        from(ipc::Rect::new(x, y, right - x, bottom - y))
    }
    fn monitors(&self) -> Vec<Rect> {
        let state = self.0.state();
        if state.outputs.is_empty() {
            return vec![self.screen()];
        }
        state.outputs.iter().map(|o| from(o.rect)).collect()
    }
    fn windows(&self) -> Vec<NativeWindow> {
        self.on(true)
    }
    fn elsewhere(&self) -> Vec<NativeWindow> {
        self.on(false)
    }
    fn window(&self, id: u64) -> Option<NativeWindow> {
        let id = self.find(id)?;
        let state = self.0.state();
        let panel = || state.panels.iter().find(|p| p.id == id).map(describe_panel);
        state.window(id).map(describe).or_else(panel)
    }
    fn backdrops(&self) -> Vec<u64> {
        self.panels(ipc::PanelKind::Desktop)
    }
    fn docks(&self) -> Vec<u64> {
        self.panels(ipc::PanelKind::Dock)
    }
    fn focused(&self) -> Option<u64> {
        let state = self.0.state();
        state.window(state.active?).map(|w| describe(w).id)
    }
    fn pointer(&self) -> (i32, i32) {
        self.0.pointer().map_or((0, 0), |p| (p.x, p.y))
    }
    fn buttons(&self) -> u16 {
        self.0.pointer().map_or(0, |p| p.buttons)
    }
    fn warp_pointer(&self, x: i32, y: i32) {
        self.0.tell(&Request::WarpPointer { x, y });
    }
    fn capture(&self, window: Option<u64>, rect: Rect) -> Option<Vec<u8>> {
        let window = match window {
            Some(id) => Some(self.find(id)?),
            None => None,
        };
        self.0.capture(window, to(rect))
    }
    fn outlines(&self) -> bool {
        true
    }
    fn act(&self, id: u64, action: Action) {
        let Some(id) = self.find(id) else {
            return;
        };
        let size = |v: Option<u32>| v.map(|v| v.min(16384) as i32);
        let action = match action {
            Action::Configure { x, y, w, h } => ipc::Action::Configure {
                x,
                y,
                w: size(w),
                h: size(h),
            },
            Action::Raise => ipc::Action::Raise,
            Action::Show => ipc::Action::Show,
            Action::Minimize => ipc::Action::Minimize,
            Action::Focus => ipc::Action::Activate,
        };
        self.0.act(id, action);
    }

    fn icon(&self, id: u64) -> Option<Vec<u32>> {
        let id = self.find(id)?;
        let state = self.0.state();
        let window = state.window(id)?;
        let mut icons = self.1.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(icon) = icons.get(&window.app_id) {
            return Some(icon.clone());
        }
        let icon = load_icon(&window.app_id, window.pid)?;
        icons.insert(window.app_id.clone(), icon.clone());
        Some(icon)
    }

    fn desktops(&self) -> Option<Desktops> {
        let state = self.0.state();
        Some(Desktops {
            current: state.desktop,
            names: state.desktops.clone(),
            own: None,
        })
    }
    fn desktop_of(&self, id: u64) -> Option<u32> {
        let id = self.find(id)?;
        self.0.state().window(id).map(|w| w.desktop)
    }
    fn switch_desktop(&self, index: u32) {
        self.0.tell(&Request::SwitchDesktop(index));
    }
    fn set_desktop_count(&self, count: u32) {
        self.0.tell(&Request::SetDesktops(count));
    }
    fn moves_windows(&self) -> bool {
        true
    }
    fn move_to_desktop(&self, id: u64, index: u32) {
        if let Some(id) = self.find(id) {
            self.0.act(id, ipc::Action::ToDesktop(index));
        }
    }
    fn watch_desktops(&self, changed: Box<dyn Fn() + Send + Sync>) {
        self.0.watch(move |before, now| {
            let desktops = |s: &ipc::State| (s.desktop, s.showing_desktop, s.desktops.len());
            if desktops(before) != desktops(now) {
                changed();
            }
        });
    }
    fn showing_desktop(&self) -> Option<bool> {
        Some(self.0.state().showing_desktop)
    }
    fn show_desktop(&self, show: bool) {
        self.0.tell(&Request::ShowDesktop(show));
    }

    // Our own windows; their handles are their surfaces.

    fn capture_own(&self, handle: u64, rect: Rect) -> Option<Vec<u8>> {
        let id = self.find(handle)?;
        let state = self.0.state();
        let window = state.window(id)?;
        let (frame, inside) = (window.rect, window.inside);
        let mut rect = to(rect);
        rect.x += inside.x - frame.x;
        rect.y += inside.y - frame.y;
        self.0.capture(Some(id), rect)
    }
    fn watch_places(&self, moved: Box<dyn Fn(u64, i32, i32) + Send + Sync>) -> bool {
        let pid = std::process::id() as i32;
        self.0.watch(move |before, now| {
            for w in now.windows.iter().filter(|w| w.pid == pid) {
                let at = |w: &ipc::Window| (w.inside.x, w.inside.y);
                if before.window(w.id).map(at) != Some(at(w)) {
                    moved(w.surface.into(), w.inside.x, w.inside.y);
                }
            }
        });
        true
    }
    fn place_own(&self, handle: u64, x: i32, y: i32) {
        // The size stays the client's.
        self.0.place(handle as u32, ipc::Rect::new(x, y, 0, 0));
    }
    fn own_popup(&self, handle: u64, rect: Rect, _dock: bool) {
        self.place_own(handle, rect.x, rect.y);
    }
    fn focus_own(&self, handle: u64, on: bool) {
        self.0.surface(handle as u32, SurfaceOp::Focus(on));
    }
    fn put_under_docks(&self, handle: u64) {
        self.0.surface(handle as u32, SurfaceOp::UnderDocks(true));
    }
    fn shape_own(&self, handle: u64, _bounding: Option<&[Rect]>, input: Option<&[Rect]>) {
        let input = input.map(|rects| rects.iter().copied().map(to).collect());
        self.0.surface(handle as u32, SurfaceOp::Shape(input));
    }

    fn clipboard_text(&self) -> Option<String> {
        self.0.clipboard()
    }
    fn watch_clipboard(&self, taken: Box<dyn Fn() + Send + Sync>) {
        self.0.watch(move |before, now| {
            if before.copies != now.copies {
                taken();
            }
        });
    }
    fn set_clipboard_text(&self, text: &str) {
        self.0.tell(&Request::SetClipboard(text.into()));
    }

    fn has_touchpad(&self) -> bool {
        self.0.state().touchpad
    }
    fn watch_swipes(
        &self,
        swiped: Box<dyn Fn(Swipe) + Send + Sync>,
        // The compositor gives swipes nothing to do.
        _changed: Box<dyn Fn() + Send + Sync>,
    ) {
        self.0.watch_swipes(swiped);
    }

    fn look(&self) -> Look {
        Look::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_ids_become_classes() {
        assert_eq!(class_of("org.mozilla.firefox"), "firefox");
        assert_eq!(class_of("foot"), "foot");
        assert_eq!(class_of("Alacritty"), "Alacritty");
    }
}
