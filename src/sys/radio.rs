//! Bluetooth and Wi-Fi switches.

use windows::core::Result;
use windows::Devices::Radios::*;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::WiFi::*;
use windows::Networking::Connectivity::NetworkInformation;

pub enum Kind {
    Bluetooth,
    Wifi,
}

#[derive(Default)]
pub struct Radios {
    pub bluetooth: Option<bool>,
    pub wifi: Option<bool>,
}

fn all() -> Result<Vec<Radio>> {
    Ok(Radio::GetRadiosAsync()?.join()?.into_iter().collect())
}

pub fn get() -> Radios {
    let mut out = Radios::default();
    for r in all().unwrap_or_default() {
        let on = r.State().is_ok_and(|s| s == RadioState::On);
        match r.Kind() {
            Ok(RadioKind::Bluetooth) => out.bluetooth = Some(out.bluetooth.unwrap_or(false) || on),
            Ok(RadioKind::WiFi) => out.wifi = Some(out.wifi.unwrap_or(false) || on),
            _ => {}
        }
    }
    out
}

pub fn set(kind: Kind, on: bool) -> Result<()> {
    let want = match kind {
        Kind::Bluetooth => RadioKind::Bluetooth,
        Kind::Wifi => RadioKind::WiFi,
    };
    Radio::RequestAccessAsync()?.join()?;
    for r in all()? {
        if r.Kind()? == want {
            r.SetStateAsync(if on { RadioState::On } else { RadioState::Off })?.join()?;
        }
    }
    Ok(())
}

/// Whether Wi-Fi is on, without the dozen libraries behind the radio API above.
pub fn wifi_on() -> Option<bool> {
    unsafe {
        let (mut version, mut h) = (0, HANDLE::default());
        if WlanOpenHandle(2, None, &mut version, &mut h) != 0 {
            return None;
        }
        let mut list = std::ptr::null_mut::<WLAN_INTERFACE_INFO_LIST>();
        let mut on = None;
        if WlanEnumInterfaces(h, None, &mut list) == 0 {
            for i in 0..(*list).dwNumberOfItems as usize {
                let id = (*(&raw const (*list).InterfaceInfo).cast::<WLAN_INTERFACE_INFO>().add(i)).InterfaceGuid;
                let (mut size, mut data) = (0, std::ptr::null_mut());
                if WlanQueryInterface(h, &id, wlan_intf_opcode_radio_state, None, &mut size, &mut data, None) == 0 {
                    let r = &*data.cast::<WLAN_RADIO_STATE>();
                    let any = r.PhyRadioState.iter().take(r.dwNumberOfPhys as usize).any(|p| p.dot11SoftwareRadioState == dot11_radio_state_on && p.dot11HardwareRadioState == dot11_radio_state_on);
                    on = Some(on.unwrap_or(false) || any);
                    WlanFreeMemory(data);
                }
            }
            WlanFreeMemory(list.cast());
        }
        WlanCloseHandle(h, None);
        on
    }
}

/// Name of the connected network, or empty when offline.
pub fn network_name() -> String {
    NetworkInformation::GetInternetConnectionProfile().and_then(|p| p.ProfileName()).map(|s| s.to_string()).unwrap_or_default()
}
