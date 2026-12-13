//! Can an unpackaged process read the user's toast notifications?
fn main() -> windows::core::Result<()> {
    use windows::UI::Notifications::Management::{
        UserNotificationListener, UserNotificationListenerAccessStatus,
    };
    use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds};
    let listener = UserNotificationListener::Current()?;
    let status = listener.GetAccessStatus()?;
    println!("access status: {status:?}");
    if status != UserNotificationListenerAccessStatus::Allowed {
        let asked = listener.RequestAccessAsync()?.join()?;
        println!("requested: {asked:?}");
    }
    let list = listener
        .GetNotificationsAsync(NotificationKinds::Toast)?
        .join()?;
    println!("{} notifications", list.Size()?);
    for n in list {
        let app = n
            .AppInfo()
            .and_then(|a| a.DisplayInfo())
            .and_then(|d| d.DisplayName())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let texts: Vec<String> = n
            .Notification()?
            .Visual()?
            .GetBinding(&KnownNotificationBindings::ToastGeneric()?)
            .and_then(|b| b.GetTextElements())
            .map(|t| {
                t.into_iter()
                    .filter_map(|e| e.Text().ok())
                    .map(|s| s.to_string())
                    .collect()
            })
            .unwrap_or_default();
        // Only sizes: the texts are the user's private messages.
        let sizes: Vec<usize> = texts.iter().map(|t| t.chars().count()).collect();
        let when = n
            .CreationTime()
            .map(|t| t.UniversalTime)
            .unwrap_or_default();
        // 100 ns since 1601: as Unix seconds.
        let unix = when / 10_000_000 - 11_644_473_600;
        println!("- [{}] {app} @{unix}: text lengths {sizes:?}", n.Id()?);
    }
    Ok(())
}
