//! Do not disturb, through the shell's own quiet-hours object (undocumented, checked for failure).

use crate::apps::take;
use windows::core::{interface, Interface, IUnknown, IUnknown_Vtbl, GUID, HRESULT, HSTRING, PCWSTR, PWSTR};
use windows::Win32::System::Com::*;

const QUIET_HOURS_SETTINGS: GUID = GUID::from_u128(0xf53321fa_34f8_4b7f_b9a3_361877cb94cf);
const OFF: &str = "Microsoft.QuietHoursProfile.Unrestricted";
const ON: &str = "Microsoft.QuietHoursProfile.PriorityOnly";

#[interface("6bff4732-81ec-4ffb-ae67-b6c1bc29631f")]
unsafe trait IQuietHoursSettings: IUnknown {
    fn UserSelectedProfile(&self, out: *mut PWSTR) -> HRESULT;
    fn SetUserSelectedProfile(&self, id: PCWSTR) -> HRESULT;
}

fn settings() -> Option<IQuietHoursSettings> {
    unsafe {
        let u: IUnknown = CoCreateInstance(&QUIET_HOURS_SETTINGS, None, CLSCTX_LOCAL_SERVER | CLSCTX_INPROC_SERVER).ok()?;
        u.cast().ok()
    }
}

pub fn get() -> Option<bool> {
    unsafe {
        let mut p = PWSTR::null();
        settings()?.UserSelectedProfile(&mut p).ok().ok()?;
        (!p.is_null()).then(|| take(p)).flatten().map(|s| s != OFF)
    }
}

pub fn toggle() {
    if let (Some(s), Some(on)) = (settings(), get()) {
        let id = HSTRING::from(if on { OFF } else { ON });
        let _ = unsafe { s.SetUserSelectedProfile(PCWSTR(id.as_ptr())) };
    }
}
