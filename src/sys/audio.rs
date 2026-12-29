//! Master volume and the default output device.

use crate::apps::take;
use windows::core::{interface, Interface, IUnknown, IUnknown_Vtbl, Result, GUID, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;

#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub id: String,
    pub name: String,
    pub current: bool,
}

pub fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

fn endpoint(en: &IMMDeviceEnumerator) -> Result<IAudioEndpointVolume> {
    unsafe { en.GetDefaultAudioEndpoint(eRender, eMultimedia)?.Activate(CLSCTX_ALL, None) }
}

pub fn get_with(en: &IMMDeviceEnumerator) -> Result<(f32, bool)> {
    unsafe {
        let e = endpoint(en)?;
        Ok((e.GetMasterVolumeLevelScalar()?, e.GetMute()?.as_bool()))
    }
}

pub fn get() -> Result<(f32, bool)> {
    get_with(&enumerator()?)
}

pub fn set_with(en: &IMMDeviceEnumerator, level: f32, mute: Option<bool>) -> Result<()> {
    unsafe {
        let e = endpoint(en)?;
        e.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null())?;
        if let Some(m) = mute {
            e.SetMute(m, std::ptr::null())?;
        }
        Ok(())
    }
}

pub fn set(level: f32, mute: Option<bool>) -> Result<()> {
    set_with(&enumerator()?, level, mute)
}

pub fn outputs_with(en: &IMMDeviceEnumerator) -> Result<Vec<Output>> {
    unsafe {
        let current = en.GetDefaultAudioEndpoint(eRender, eMultimedia).and_then(|d| d.GetId()).ok().and_then(|p| take(p)).unwrap_or_default();
        let list = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let count = list.GetCount()?;
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let d = list.Item(i)?;
            let Some(id) = take(d.GetId()?) else { continue };
            let value = d.OpenPropertyStore(STGM_READ)?.GetValue(&PKEY_Device_FriendlyName)?;
            let name = PropVariantToStringAlloc(&value).ok().and_then(|p| take(p)).unwrap_or_else(|| "Speakers".into());
            out.push(Output { current: id == current, id, name });
        }
        Ok(out)
    }
}

pub fn outputs() -> Result<Vec<Output>> {
    outputs_with(&enumerator()?)
}

// The interface the Windows sound settings use to change the default device. It is not in the
// SDK but has been stable since Windows 7. Only the method we need is given a real signature.
#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn r0(&self) -> HRESULT;
    fn r1(&self) -> HRESULT;
    fn r2(&self) -> HRESULT;
    fn r3(&self) -> HRESULT;
    fn r4(&self) -> HRESULT;
    fn r5(&self) -> HRESULT;
    fn r6(&self) -> HRESULT;
    fn r7(&self) -> HRESULT;
    fn r8(&self) -> HRESULT;
    fn r9(&self) -> HRESULT;
    fn SetDefaultEndpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
}

const POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

pub fn set_output(id: &str) -> Result<()> {
    unsafe {
        let unk: IUnknown = CoCreateInstance(&POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)?;
        let policy: IPolicyConfig = unk.cast()?;
        let id = HSTRING::from(id);
        for role in [eConsole, eMultimedia, eCommunications] {
            policy.SetDefaultEndpoint(PCWSTR(id.as_ptr()), role).ok()?;
        }
        Ok(())
    }
}
