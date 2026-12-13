//! Read-only probe of what Control Center shows: radios, network, media.
fn main() -> windows::core::Result<()> {
    use windows::Devices::Radios::Radio;
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager as Media;
    use windows::Networking::Connectivity::NetworkInformation;
    println!("radio access: {:?}", Radio::RequestAccessAsync()?.join()?);
    for radio in Radio::GetRadiosAsync()?.join()? {
        println!(
            "radio {:?} {} {:?}",
            radio.Kind()?,
            radio.Name()?,
            radio.State()?
        );
    }
    match NetworkInformation::GetInternetConnectionProfile() {
        Ok(p) => println!(
            "network: {} (wlan: {})",
            p.ProfileName()?,
            p.IsWlanConnectionProfile()?
        ),
        Err(e) => println!("network: none ({e})"),
    }
    let media = Media::RequestAsync()?.join()?;
    match media.GetCurrentSession() {
        Ok(s) => {
            let p = s.TryGetMediaPropertiesAsync()?.join()?;
            println!(
                "media: {} — title {} chars, artist {} chars, {:?}",
                s.SourceAppUserModelId()?,
                p.Title()?.len(),
                p.Artist()?.len(),
                s.GetPlaybackInfo()?.PlaybackStatus()?
            );
        }
        Err(_) => println!("media: no session"),
    }
    Ok(())
}
