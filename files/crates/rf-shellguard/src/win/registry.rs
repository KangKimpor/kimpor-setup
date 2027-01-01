//! The real registry side. The guard reads the Shell value and, in the fall-back, takes it back. It never turns the switch on: that is
//! the Settings page's decision, in another program.
//! NOT RUN by the author of this crate (exercised only through `MemRegistry`).

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW};
use windows::core::{PCWSTR, w};

use crate::sys::Registry;
use crate::winro;

pub struct RealRegistry;

impl Registry for RealRegistry {
    fn read_shell_value(&mut self) -> Result<Option<String>, String> {
        winro::read_shell_value()
    }

    fn read_override_policy(&mut self) -> Result<Option<u32>, String> {
        winro::read_override_policy()
    }

    /// Changes `HKCU\Software\Microsoft\Windows NT\CurrentVersion\Winlogon\Shell`, that one value and nothing else.
    fn take_shell_value_back(&mut self, previous: Option<&str>) -> Result<bool, String> {
        if !winro::read_shell_value()?.is_some_and(|v| crate::is_ours(&v)) {
            return Ok(false);
        }
        let name = super::wide(winro::winlogon_key());
        let mut key = HKEY::default();
        // SAFETY: NUL-terminated strings; `key` is a valid out-pointer.
        let opened = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(name.as_ptr()), None, KEY_SET_VALUE, &mut key) };
        if opened != ERROR_SUCCESS {
            return Err(format!("opening the Winlogon key failed ({})", opened.0));
        }
        let done = match previous {
            Some(v) => {
                let bytes: Vec<u8> = v.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect();
                // SAFETY: `key` is open with the set-value right; the bytes are a NUL-terminated string.
                unsafe { RegSetValueExW(key, w!("Shell"), None, REG_SZ, Some(&bytes)) }
            }
            // SAFETY: as above.
            None => unsafe { RegDeleteValueW(key, w!("Shell")) },
        };
        // SAFETY: `key` was opened above.
        unsafe {
            let _ = RegCloseKey(key);
        }
        if done == ERROR_SUCCESS || done == ERROR_FILE_NOT_FOUND { Ok(done == ERROR_SUCCESS) } else { Err(format!("changing the Shell value failed ({})", done.0)) }
    }
}
