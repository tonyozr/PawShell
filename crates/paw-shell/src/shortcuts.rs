//! What the keyboard shortcuts do (`paw_core::shortcuts`): those the shell
//! does itself. The others are keys for the app in front, typed where the
//! keyboard is watched.

use std::cell::RefCell;

use gpui::{App, Entity};
use paw_core::WindowId;
#[cfg(not(windows))]
use paw_core::media_keys::MediaKey;
use paw_core::shortcuts::{Action, Pressed, Profile, ShortcutsConfig};

use crate::platform::{self, Screenshot};
use crate::state::ShellState;

thread_local! {
    /// The settings in use; none when the keyboard is not watched.
    static NOW: RefCell<Option<ShortcutsConfig>> = const { RefCell::new(None) };
}

fn apply(config: &ShortcutsConfig) {
    platform::set_shortcuts(config);
    NOW.set(Some(config.clone()));
}

/// Watches the keyboard, for as long as the shell runs.
pub fn start(state: Entity<ShellState>, cx: &mut App) {
    let (tx, rx) = async_channel::unbounded();
    if !platform::watch_keyboard(tx) {
        log::warn!("cannot watch the keyboard: no shortcuts");
        return;
    }
    apply(&state.read(cx).config.shortcuts);
    cx.observe(&state, |state, cx| {
        let now = &state.read(cx).config.shortcuts;
        if NOW.with_borrow(|last| last.as_ref() != Some(now)) {
            apply(now);
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        while let Ok(pressed) = rx.recv().await {
            cx.update(|cx| match pressed {
                Pressed::Super => crate::apps::toggle(cx),
                Pressed::Action { action, back } => run(action, back, &state, cx),
                #[cfg(not(windows))]
                Pressed::Media(key) => media_key(key, cx),
                // They come through the shell hook there.
                #[cfg(windows)]
                Pressed::Media(_) => {}
                Pressed::Recorded(chord) => crate::settings::recorded(chord, cx),
            });
        }
    })
    .detach();
}

/// An action's combination, for a menu; `None` when it has none or the
/// shell has no shortcuts now.
pub fn hint(action: Action) -> Option<String> {
    NOW.with_borrow(|now| {
        let config = now.as_ref().filter(|c| c.profile != Profile::Off)?;
        Some(config.chord(action)?.symbols())
    })
}

/// A key for volume, brightness and the like.
#[cfg(not(windows))]
fn media_key(key: MediaKey, cx: &mut App) {
    match key {
        MediaKey::BrightnessDown => platform::step_brightness(-1),
        MediaKey::BrightnessUp => platform::step_brightness(1),
        MediaKey::Overview => corners("overview"),
        MediaKey::Apps => crate::apps::toggle(cx),
        MediaKey::MicrophoneMute => platform::toggle_microphone(),
        MediaKey::Player(command) => platform::media(command),
        MediaKey::Mute => platform::toggle_muted(),
        MediaKey::VolumeDown => platform::step_volume(-1),
        MediaKey::VolumeUp => platform::step_volume(1),
        MediaKey::Eject => platform::eject_discs(),
    }
}

fn run(action: Action, back: bool, state: &Entity<ShellState>, cx: &mut App) {
    match action {
        Action::Apps => return crate::apps::toggle(cx),
        Action::Notifications => return crate::desktop::toggle_center(cx),
        Action::TaskManager => return platform::open_task_manager(),
        Action::Lock => return platform::power(platform::Power::Lock),
        Action::ScreenshotScreen => return platform::screenshot(Screenshot::Screen),
        Action::ScreenshotArea => return platform::screenshot(Screenshot::Area),
        Action::ScreenshotTool => return platform::screenshot(Screenshot::Tool),
        Action::Overview => return corners("overview"),
        Action::AppWindows => return corners("app-windows"),
        Action::ShowDesktop => return corners("desktop"),
        _ => {}
    }
    // Something of the shell's own is open over the app: that is what is
    // meant, not the app under it.
    let menu = crate::menu::any_open();
    crate::menu::close_all(cx);
    if crate::apps::close(cx) | crate::center::close(cx) | crate::control::close(cx) | menu {
        return;
    }
    let s = state.read(cx);
    if action == Action::SwitchWindows {
        if let Some(id) = s.recent_window(back) {
            s.activate_window(id);
        }
        return;
    }
    let Some(active) = s.active_window().map(|w| w.id) else {
        return;
    };
    let here = |all: Vec<WindowId>| -> Vec<WindowId> {
        (all.into_iter())
            .filter(|id| s.window_info(*id).is_some_and(|w| !w.elsewhere))
            .collect()
    };
    let windows = s.windows_with(active);
    match action {
        Action::Minimize => s.minimize_windows(&[active]),
        Action::MinimizeAll | Action::Hide => s.minimize_windows(&here(windows)),
        Action::HideOthers => s.minimize_windows(&s.other_apps_windows()),
        Action::Zoom => {
            if let Some(backend) = s.backends.get(active.backend) {
                backend.zoom(active);
            }
        }
        Action::Close | Action::CloseWindow => s.close_windows(&[active]),
        Action::CloseAll => s.close_windows(&here(windows)),
        Action::Quit => s.close_windows(&windows),
        Action::NextWindow => {
            let windows = here(windows);
            if let Some(next) = beside(&windows, active, back) {
                s.activate_window(next);
            }
        }
        _ => {}
    }
}

/// The one after `at`, or before it, going round.
fn beside<T: PartialEq + Copy>(all: &[T], at: T, back: bool) -> Option<T> {
    let place = all.iter().position(|w| *w == at)?;
    let step = if back { all.len() - 1 } else { 1 };
    let next = all[(place + step) % all.len()];
    (next != at).then_some(next)
}

/// Asks Hot Corners for what its corners do: the one running, or one that
/// comes for this only.
fn corners(action: &str) {
    let Some(program) = paw_core::tray::HOT_CORNERS.command() else {
        log::warn!("no paw-corners beside the shell: {action} is not available");
        return;
    };
    let mut command = std::process::Command::new(&program[0]);
    paw_core::launch::widget_env(command.args(["--do", action]));
    match platform::start_kept(&mut command) {
        // Waited for, or it stays as a zombie once it ends.
        Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
        Err(err) => log::error!("{}: {err}", program[0]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_go_round() {
        assert_eq!(beside(&[1, 2, 3], 3, false), Some(1));
        assert_eq!(beside(&[1, 2, 3], 1, true), Some(3));
        assert_eq!(beside(&[1], 1, false), None);
        assert_eq!(beside(&[1, 2], 5, true), None);
    }
}
