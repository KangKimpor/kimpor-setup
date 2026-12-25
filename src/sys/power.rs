use windows::Win32::System::Power::*;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Power {
    pub plugged: bool,
    pub battery: Option<u8>,
}

pub fn status() -> Power {
    let mut s = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut s) }.is_err() {
        return Power { plugged: true, battery: None };
    }
    let has_battery = s.BatteryFlag & 128 == 0 && s.BatteryLifePercent <= 100;
    Power { plugged: s.ACLineStatus != 0, battery: has_battery.then_some(s.BatteryLifePercent) }
}
