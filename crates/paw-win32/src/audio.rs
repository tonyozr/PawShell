//! Sound output: the default speaker's volume and mute, and the choice of
//! output device (what Explorer's volume flyout offers).
//!
//! Every call sets up COM on the calling thread as multithreaded: call from
//! a background thread, not from the UI thread.

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, ERole, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture,
    eCommunications, eConsole, eMultimedia, eRender,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, STGM_READ,
};
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR, PWSTR, Result};

pub use paw_core::{AudioOutput, AudioState};

/// Reads the default output's volume and the list of outputs. `None` when
/// there is no output device at all.
pub fn state() -> Option<AudioState> {
    // Own thread, own (multithreaded) COM apartment: see controls::state.
    std::thread::scope(|scope| scope.spawn(read_state).join().ok().flatten())
}

fn read_state() -> Option<AudioState> {
    let result = (|| -> Result<AudioState> {
        let enumerator = enumerator()?;
        let default = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia)? };
        let default_id = device_id(&default)?;
        let endpoint = volume_of(&default)?;
        let volume = unsafe { endpoint.GetMasterVolumeLevelScalar()? };
        let muted = unsafe { endpoint.GetMute()?.as_bool() };
        let devices = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)? };
        let mut outputs = Vec::new();
        for i in 0..unsafe { devices.GetCount()? } {
            let device = unsafe { devices.Item(i)? };
            let id = device_id(&device)?;
            outputs.push(AudioOutput {
                name: friendly_name(&device).unwrap_or_else(|_| id.clone()),
                default: id == default_id,
                id,
            });
        }
        outputs.sort_by_key(|o| o.name.to_lowercase());
        Ok(AudioState {
            volume,
            muted,
            outputs,
        })
    })();
    result.ok()
}

/// Sets the default output's volume (0.0 – 1.0); a change unmutes.
pub fn set_volume(volume: f32) -> Result<()> {
    let endpoint = default_volume()?;
    unsafe {
        endpoint.SetMasterVolumeLevelScalar(volume.clamp(0., 1.), std::ptr::null())?;
        endpoint.SetMute(false, std::ptr::null())
    }
}

pub fn set_muted(muted: bool) -> Result<()> {
    let endpoint = default_volume()?;
    unsafe { endpoint.SetMute(muted, std::ptr::null()) }
}

/// Louder or quieter by `steps` of 2 %, as the volume keys do on Windows.
pub fn step_volume(steps: i32) -> Result<()> {
    let now = unsafe { default_volume()?.GetMasterVolumeLevelScalar()? };
    set_volume(stepped(now, steps))
}

fn stepped(volume: f32, steps: i32) -> f32 {
    (((volume * 50.).round() + steps as f32) / 50.).clamp(0., 1.)
}

pub fn toggle_muted() -> Result<()> {
    let endpoint = default_volume()?;
    unsafe {
        let muted = endpoint.GetMute()?.as_bool();
        endpoint.SetMute(!muted, std::ptr::null())
    }
}

/// Mutes the microphone calls use, or lets it be heard again.
pub fn toggle_microphone_muted() -> Result<()> {
    unsafe {
        let device = enumerator()?.GetDefaultAudioEndpoint(eCapture, eCommunications)?;
        let endpoint = volume_of(&device)?;
        let muted = endpoint.GetMute()?.as_bool();
        endpoint.SetMute(!muted, std::ptr::null())
    }
}

/// Makes `id` the default output, for every role (like the sound flyout).
pub fn set_default_output(id: &str) -> Result<()> {
    init_com();
    let id = HSTRING::from(id);
    for role in [eConsole, eMultimedia, eCommunications] {
        policy_set_default(&id, role)?;
    }
    Ok(())
}

fn init_com() {
    // Fails harmlessly when the thread already has COM.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    init_com();
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

fn default_volume() -> Result<IAudioEndpointVolume> {
    let device = unsafe { enumerator()?.GetDefaultAudioEndpoint(eRender, eMultimedia)? };
    volume_of(&device)
}

fn volume_of(device: &IMMDevice) -> Result<IAudioEndpointVolume> {
    unsafe { device.Activate(CLSCTX_ALL, None) }
}

fn device_id(device: &IMMDevice) -> Result<String> {
    unsafe { take_string(device.GetId()?) }
}

fn friendly_name(device: &IMMDevice) -> Result<String> {
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ)?;
        let value = store.GetValue(&PKEY_Device_FriendlyName)?;
        take_string(PropVariantToStringAlloc(&value)?)
    }
}

/// Copies a COM-allocated string and frees it.
unsafe fn take_string(text: PWSTR) -> Result<String> {
    let result = unsafe { text.to_string() }.map_err(|_| windows::core::Error::empty());
    unsafe { CoTaskMemFree(Some(text.0 as *const _)) };
    result
}

/// The undocumented interface Windows' own sound settings use to change the
/// default device (stable since Windows 7): `IPolicyConfig`. Only its
/// `SetDefaultEndpoint` is called, through the vtable: after IUnknown's 3
/// methods come 10 others, so it is entry 13.
const POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
const IID_POLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
const SET_DEFAULT_ENDPOINT: usize = 13;

fn policy_set_default(id: &HSTRING, role: ERole) -> Result<()> {
    type SetDefault = unsafe extern "system" fn(*mut std::ffi::c_void, PCWSTR, ERole) -> HRESULT;
    let unknown: IUnknown = unsafe { CoCreateInstance(&POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)? };
    let mut policy = std::ptr::null_mut();
    unsafe { unknown.query(&IID_POLICY_CONFIG, &mut policy).ok()? };
    let result = unsafe {
        let vtable = *(policy as *const *const usize);
        let set_default: SetDefault = std::mem::transmute(*vtable.add(SET_DEFAULT_ENDPOINT));
        let result = set_default(policy, PCWSTR(id.as_ptr()), role);
        // Release (IUnknown entry 2) the reference `query` added.
        let release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32 =
            std::mem::transmute(*vtable.add(2));
        release(policy);
        result
    };
    result.ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn volume_steps() {
        assert!((super::stepped(0.26, 1) - 0.28).abs() < 1e-4);
        assert!((super::stepped(0.26, -1) - 0.24).abs() < 1e-4);
        assert_eq!(super::stepped(0.99, 1), 1.);
        assert_eq!(super::stepped(0.01, -1), 0.);
    }
}
