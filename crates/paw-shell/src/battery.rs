//! The battery: its icon in the menu bar, the menu under it and the
//! warnings as it runs out.

use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext as _, Entity, Hsla, IntoElement, ParentElement, Pixels, Point, Styled, div, px,
    rgb, svg,
};
use paw_core::power::{Battery, Warner, Warning};
use paw_core::{MenuItem, Notification, NotificationTarget};

use crate::menu::{self, Placement};
use crate::platform;
use crate::state::ShellState;

/// Follows the battery from here on.
pub fn start(state: Entity<ShellState>, cx: &mut App) {
    let (tx, rx) = async_channel::unbounded();
    let demo = std::env::var("PAWSHELL_DEMO_BATTERY").ok();
    let pretends = demo.is_some();
    match demo.as_deref().map(pretended) {
        Some(steps) => {
            cx.spawn(async move |cx| {
                for battery in steps {
                    let _ = tx.send(battery).await;
                    let pause = std::time::Duration::from_secs(4);
                    cx.background_executor().timer(pause).await;
                }
            })
            .detach();
        }
        None => platform::watch_battery(move |battery| {
            let _ = tx.send_blocking(battery);
        }),
    }
    cx.spawn(async move |cx| {
        let mut warner = Warner::default();
        while let Ok(battery) = rx.recv().await {
            let mut warning = warner.check(battery.as_ref());
            if warning.is_some() && !pretends {
                let ours = cx.background_spawn(async { platform::warns_of_battery() });
                if !ours.await {
                    warning = None;
                }
            }
            cx.update(|cx| {
                if let (Some(warning), Some(battery)) = (warning, &battery) {
                    warn(warning, battery, cx);
                }
                state.update(cx, |state, cx| {
                    state.battery = battery;
                    cx.notify();
                });
            });
        }
    })
    .detach();
}

/// Development aid, for computers without one: PAWSHELL_DEMO_BATTERY=25,12,4+
/// is a battery at these levels one after another, with a plus plugged in.
fn pretended(steps: &str) -> Vec<Option<Battery>> {
    let step = |step: &str| {
        let plugged = step.ends_with('+');
        let level = step.trim_end_matches('+').trim().parse::<f32>().ok()? / 100.;
        Some(Battery {
            level,
            plugged,
            charging: plugged && level < 1.,
            left: Some(std::time::Duration::from_secs_f32(level * 4. * 3600.)),
            warning: Warning::at(level, 0.2, 0.05).filter(|_| !plugged),
        })
    };
    steps.split(',').map(step).collect()
}

fn warn(warning: Warning, battery: &Battery, cx: &mut App) {
    let (title, advice) = match warning {
        Warning::Low => ("Battery Low", "Plug the computer in soon."),
        Warning::Critical => (
            "Battery Almost Empty",
            "Save your work and plug the computer in.",
        ),
    };
    let notification = Notification {
        app: "Battery".into(),
        title: title.into(),
        body: format!("{}% · {}. {advice}", battery.percent(), battery.describe()),
        icon: None,
        target: NotificationTarget::None,
        buttons: Vec::new(),
    };
    match warning {
        Warning::Low => crate::notify::show(notification, cx),
        // Not held back by Do Not Disturb: work could be lost.
        Warning::Critical => crate::notify::show_anyway(notification, cx),
    }
}

/// The menu under the icon.
pub fn open_menu(at: Point<Pixels>, state: Entity<ShellState>, cx: &mut App) {
    const PERCENT: u64 = 1;
    const SETTINGS: u64 = 2;
    let Some(battery) = state.read(cx).battery.clone() else {
        return;
    };
    let shown = state.read(cx).config.menubar.battery_percent;
    let now = format!("{}% · {}", battery.percent(), battery.describe());
    menu::open(
        vec![
            MenuItem::command(now, 0).disabled(),
            MenuItem::separator(),
            MenuItem::command("Show Percentage", PERCENT).checked(shown),
            MenuItem::separator(),
            MenuItem::command("Battery Settings…", SETTINGS),
        ],
        Placement::Below(at),
        move |command, cx| match command {
            PERCENT => state.update(cx, |state, cx| {
                state.edit_items(|m| m.battery_percent = !shown, cx);
            }),
            SETTINGS => platform::battery_settings(),
            _ => {}
        },
        |_| {},
        cx,
    );
}

/// The icon, as full as the battery is; plugged in with a bolt over it.
pub fn icon(battery: &Battery, color: Hsla) -> impl IntoElement {
    const WIDTH: f32 = 22.;
    const INSIDE: f32 = WIDTH - 4.;
    let fill = match battery.warning {
        Some(_) => rgb(0xff453a).into(),
        None if battery.plugged => color.opacity(0.45),
        None => color,
    };
    div()
        .flex()
        .items_center()
        .child(
            div()
                .relative()
                .w(px(WIDTH))
                .h(px(12.))
                .p(px(1.))
                .rounded(px(3.5))
                .border_1()
                .border_color(color.opacity(0.7))
                .child(
                    div()
                        .h_full()
                        // A sliver at least: it is not broken, but empty.
                        .w(px((INSIDE * battery.level).clamp(1.5, INSIDE)))
                        .rounded(px(1.5))
                        .bg(fill),
                )
                .when(battery.plugged, |d| {
                    d.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                svg()
                                    .path(paw_ui::status_icon("charging"))
                                    .size(px(11.))
                                    .text_color(color),
                            ),
                    )
                }),
        )
        .child(
            div()
                .ml(px(1.))
                .w(px(1.5))
                .h(px(4.))
                .rounded_r(px(1.))
                .bg(color.opacity(0.7)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pretends_as_told() {
        let steps = pretended("25,12, 4+,none");
        let levels: Vec<Option<u32>> = (steps.iter())
            .map(|b| b.as_ref().map(Battery::percent))
            .collect();
        assert_eq!(levels, [Some(25), Some(12), Some(4), None]);
        let warnings = steps.iter().flatten().map(|b| b.warning);
        assert_eq!(
            warnings.collect::<Vec<_>>(),
            [None, Some(Warning::Low), None]
        );
    }
}
