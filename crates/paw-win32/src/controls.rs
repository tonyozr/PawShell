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
    let can = session.GetPlaybackInfo()?.Controls()?;
    let _ = match command {
        MediaCommand::PlayPause => session.TryTogglePlayPauseAsync()?.join()?,
        MediaCommand::Play => session.TryPlayAsync()?.join()?,
        MediaCommand::Pause => session.TryPauseAsync()?.join()?,
        MediaCommand::Stop => session.TryStopAsync()?.join()?,
        MediaCommand::Next => session.TrySkipNextAsync()?.join()?,
        MediaCommand::Previous => session.TrySkipPreviousAsync()?.join()?,
        // Few players wind, and those that do not still answer "done". A
        // jump does as well.
        MediaCommand::FastForward if can.IsFastForwardEnabled()? => {
            session.TryFastForwardAsync()?.join()?
        }
        MediaCommand::Rewind if can.IsRewindEnabled()? => session.TryRewindAsync()?.join()?,
        MediaCommand::FastForward => jump(&session, JUMP)?,
        MediaCommand::Rewind => jump(&session, -JUMP)?,
    };
    Ok(())
}

/// Ten seconds, in the units of WinRT (100 ns).
const JUMP: i64 = 10 * 10_000_000;

fn jump(session: &Session, by: i64) -> Result<bool> {
    let timeline = session.GetTimelineProperties()?;
    let mut at = timeline.Position()?.Duration;
    // The position is as of when the player last told it.
    if session.GetPlaybackInfo()?.PlaybackStatus()? == Playback::Playing {
        let told = timeline.LastUpdatedTime()?.UniversalTime;
        let now = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
        let now = (i64::from(now.dwHighDateTime) << 32) | i64::from(now.dwLowDateTime);
        if told > 0 {
            at += (now - told).max(0);
        }
    }
    let to = (at + by).clamp(0, timeline.EndTime()?.Duration.max(0));
    session.TryChangePlaybackPositionAsync(to)?.join()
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

/// What plays now; blocks.
pub fn playing() -> Option<NowPlaying> {
    init();
    now_playing().ok().flatten()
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
