//! Windows' own notifications (toasts), for shell mode: without Explorer
//! nobody shows them. We read new ones from the user's notification list
//! (`UserNotificationListener`, allowed for desktop apps) and hand them to
//! the shell, which shows its own banners, as on every platform.
//!
//! It does not tell of a toast's buttons: see [`buttons`].
//!
//! The listener's change event needs a packaged app, so the list is polled.

mod buttons;

use std::collections::HashSet;
use std::time::Duration;

use paw_core::{EventSender, Notification, NotificationTarget, ShellEvent};
use windows::UI::Notifications::Management::{
    UserNotificationListener, UserNotificationListenerAccessStatus,
};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, UserNotification};

const POLL: Duration = Duration::from_millis(1500);
const ICON_SIZE: u32 = 64;

/// Starts watching on a thread of its own. Notifications already in the
/// list are not shown again.
pub fn start(events: EventSender) {
    let spawned = std::thread::Builder::new()
        .name("paw-toasts".into())
        .spawn(move || {
            if let Err(err) = watch(&events) {
                log::warn!("Windows notifications unavailable: {err}");
            }
        });
    if let Err(err) = spawned {
        log::error!("notification thread: {err}");
    }
}

fn watch(events: &EventSender) -> windows::core::Result<()> {
    let _ = unsafe {
        windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        )
    };
    let listener = UserNotificationListener::Current()?;
    let mut status = listener.GetAccessStatus()?;
    if status != UserNotificationListenerAccessStatus::Allowed {
        status = listener.RequestAccessAsync()?.join()?;
    }
    if status != UserNotificationListenerAccessStatus::Allowed {
        log::warn!("access to notifications: {status:?} (Settings > Privacy > Notifications)");
        return Ok(());
    }
    let mut seen: HashSet<u32> = current(&listener)?
        .iter()
        .filter_map(|n| n.Id().ok())
        .collect();
    log::info!(
        "watching Windows notifications ({} already there)",
        seen.len()
    );
    loop {
        std::thread::sleep(POLL);
        let list = match current(&listener) {
            Ok(list) => list,
            Err(err) => {
                log::warn!("reading notifications: {err}");
                continue;
            }
        };
        let mut now = HashSet::new();
        for item in list {
            let Ok(id) = item.Id() else { continue };
            now.insert(id);
            if seen.contains(&id) {
                continue;
            }
            if let Some(notification) = convert(&item)
                && events
                    .send_blocking(ShellEvent::Notification(notification))
                    .is_err()
            {
                return Ok(()); // the shell is gone
            }
        }
        // Forget dismissed ones, so the set does not grow forever.
        seen = now;
    }
}

fn current(listener: &UserNotificationListener) -> windows::core::Result<Vec<UserNotification>> {
    Ok(listener
        .GetNotificationsAsync(NotificationKinds::Toast)?
        .join()?
        .into_iter()
        .collect())
}

fn convert(item: &UserNotification) -> Option<Notification> {
    let info = item.AppInfo().ok();
    let app = info
        .as_ref()
        .and_then(|i| i.DisplayInfo().ok())
        .and_then(|d| d.DisplayName().ok())
        .map(|s| s.to_string())
        .unwrap_or_default();
    let app_id = info
        .as_ref()
        .and_then(|i| i.AppUserModelId().ok())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty());
    let texts: Vec<String> = item
        .Notification()
        .ok()?
        .Visual()
        .ok()?
        .GetBinding(&KnownNotificationBindings::ToastGeneric().ok()?)
        .ok()?
        .GetTextElements()
        .ok()?
        .into_iter()
        .filter_map(|t| t.Text().ok())
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty())
        .collect();
    let (title, body) = match texts.split_first() {
        Some((title, rest)) => (title.clone(), rest.join("\n")),
        None => return None,
    };
    Some(Notification {
        buttons: item.Id().map(buttons::of_toast).unwrap_or_default(),
        icon: app_id
            .as_deref()
            .and_then(|id| crate::icon::app_id_icon(id, ICON_SIZE)),
        target: match app_id {
            Some(id) => NotificationTarget::Launch(format!("shell:AppsFolder\\{id}")),
            None => NotificationTarget::None,
        },
        app,
        title,
        body,
    })
}
