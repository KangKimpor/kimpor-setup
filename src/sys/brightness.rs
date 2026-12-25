//! Panel brightness: the ACPI backlight for laptops, DDC/CI for external monitors.

use windows::core::w;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::DeviceIoControl;

const QUERY: u32 = 0x0023_0498; // IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS
const SET: u32 = 0x0023_049C; // IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS
const BOTH: u8 = 3; // DISPLAYPOLICY_BOTH: apply on AC and battery

fn lcd<R>(f: impl FnOnce(HANDLE) -> Option<R>) -> Option<R> {
    unsafe {
        let h = CreateFileW(w!("\\\\.\\LCD"), GENERIC_READ.0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, None).ok()?;
        let r = f(h);
        let _ = CloseHandle(h);
        r
    }
}

fn external<R>(f: impl FnOnce(HANDLE) -> Option<R>) -> Option<R> {
    unsafe {
        let mon = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut n = 0;
        GetNumberOfPhysicalMonitorsFromHMONITOR(mon, &mut n).ok()?;
        let mut list = vec![PHYSICAL_MONITOR::default(); n as usize];
        GetPhysicalMonitorsFromHMONITOR(mon, &mut list).ok()?;
        let r = list.first().and_then(|m| f(m.hPhysicalMonitor));
        let _ = DestroyPhysicalMonitors(&list);
        r
    }
}

fn ddc_range(h: HANDLE) -> Option<(u32, u32, u32)> {
    let (mut lo, mut cur, mut hi) = (0, 0, 0);
    let ok = unsafe { GetMonitorBrightness(h, &mut lo, &mut cur, &mut hi) };
    (ok != 0 && hi > lo).then_some((lo, cur, hi))
}

pub fn get() -> Option<f32> {
    lcd(|h| unsafe {
        let mut b = [0u8; 3];
        let mut n = 0;
        DeviceIoControl(h, QUERY, None, 0, Some(b.as_mut_ptr().cast()), 3, Some(&mut n), None).ok()?;
        // [policy, on AC, on battery]
        let v = if super::power::status().plugged { b[1] } else { b[2] };
        (n == 3).then_some(v as f32 / 100.0)
    })
    .or_else(|| external(|h| ddc_range(h).map(|(lo, cur, hi)| (cur.saturating_sub(lo)) as f32 / (hi - lo) as f32)))
}

pub fn set(v: f32) {
    let v = v.clamp(0.0, 1.0);
    let pct = (v * 100.0).round() as u8;
    let done = lcd(|h| unsafe {
        let b = [BOTH, pct, pct];
        DeviceIoControl(h, SET, Some(b.as_ptr().cast()), 3, None, 0, Some(&mut 0), None).ok()
    });
    if done.is_none() {
        external(|h| {
            let (lo, _, hi) = ddc_range(h)?;
            unsafe { SetMonitorBrightness(h, lo + ((hi - lo) as f32 * v).round() as u32) };
            Some(())
        });
    }
}
