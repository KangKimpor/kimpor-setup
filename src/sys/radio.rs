//! Bluetooth and Wi-Fi switches.

use windows::core::Result;
use windows::Devices::Radios::*;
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

/// Name of the connected network, or empty when offline.
pub fn network_name() -> String {
    NetworkInformation::GetInternetConnectionProfile().and_then(|p| p.ProfileName()).map(|s| s.to_string()).unwrap_or_default()
}
