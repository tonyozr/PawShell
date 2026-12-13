//! Control Center's system state: radios (Wi-Fi, Bluetooth), the network in
//! use, and the media session ("now playing"). WinRT calls that block:
//! call from a background thread.

use paw_core::{ControlsState, MediaCommand, NowPlaying, RadioKind};
use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioState};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Sessions,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Playback,
};
use windows::Networking::Connectivity::NetworkInformation;
use windows::core::Result;

pub fn state() -> ControlsState {
    // On a thread of our own: a pooled thread may already be in a
    // single-threaded COM apartment (icon loading), where waiting on WinRT
    // operations fails.
    std::thread::scope(|scope| scope.spawn(read_state).join().unwrap_or_default())
}

fn read_state() -> ControlsState {
    init();
    let radios = radios().unwrap_or_else(|err| {
        log::warn!("reading radios: {err}");
        Vec::new()
    });
    let radio = |kind| {
        radios
            .iter()
            .find(|r| r.Kind().ok() == Some(kind))
            .and_then(|r| r.State().ok())
            .map(|s| s == RadioState::On)
    };
    ControlsState {
        wifi: radio(windows::Devices::Radios::RadioKind::WiFi),
        bluetooth: radio(windows::Devices::Radios::RadioKind::Bluetooth),
        network: NetworkInformation::GetInternetConnectionProfile()
            .and_then(|p| p.ProfileName())
            .map(|n| n.to_string())
            .ok()
            .filter(|n| !n.is_empty()),
        now_playing: now_playing().ok().flatten(),
    }
}

/// Turns a radio on or off (like the quick settings of Windows).
pub fn set_radio(kind: RadioKind, on: bool) -> Result<()> {
    init();
    let wanted = match kind {
        RadioKind::WiFi => windows::Devices::Radios::RadioKind::WiFi,
        RadioKind::Bluetooth => windows::Devices::Radios::RadioKind::Bluetooth,
    };
    for radio in radios()? {
        if radio.Kind()? == wanted {
            let state = if on { RadioState::On } else { RadioState::Off };
            let status = radio.SetStateAsync(state)?.join()?;
            if status != RadioAccessStatus::Allowed {
                log::warn!("{kind:?} radio: {status:?}");
            }
        }
    }
    Ok(())
}

pub fn media(command: MediaCommand) -> Result<()> {
    init();
    let Some(session) = session()? else {
        return Ok(());
    };
    let _ = match command {
        MediaCommand::PlayPause => session.TryTogglePlayPauseAsync()?.join()?,
        MediaCommand::Next => session.TrySkipNextAsync()?.join()?,
        MediaCommand::Previous => session.TrySkipPreviousAsync()?.join()?,
    };
    Ok(())
}

fn init() {
    let _ = unsafe {
        windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        )
    };
}

fn radios() -> Result<Vec<Radio>> {
    // Desktop apps may use the radios without asking (RequestAccessAsync
    // is for packaged apps). In our process the very first call fails with
    // RPC_E_CHANGED_MODE while the API sets itself up; the next one works.
    let list =
        || -> Result<Vec<Radio>> { Ok(Radio::GetRadiosAsync()?.join()?.into_iter().collect()) };
    list().or_else(|_| list())
}

fn session() -> Result<Option<Session>> {
    Ok(Sessions::RequestAsync()?.join()?.GetCurrentSession().ok())
}

fn now_playing() -> Result<Option<NowPlaying>> {
    let Some(session) = session()? else {
        return Ok(None);
    };
    let properties = session.TryGetMediaPropertiesAsync()?.join()?;
    let title = properties.Title()?.to_string();
    if title.is_empty() {
        return Ok(None);
    }
    let app = session.SourceAppUserModelId()?.to_string();
    // "Chrome", "Spotify.exe", "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic".
    let app = app
        .rsplit('!')
        .next()
        .unwrap_or(&app)
        .trim_end_matches(".exe")
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_string();
    Ok(Some(NowPlaying {
        title,
        artist: properties.Artist()?.to_string(),
        app,
        playing: session.GetPlaybackInfo()?.PlaybackStatus()? == Playback::Playing,
    }))
}
