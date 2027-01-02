//! Muting the notification banners: Windows' own "Do not disturb" switch.
//!
//! Windows keeps it as the user's selected "quiet hours" profile, reached through the COM interface its own Settings page uses
//! (`IQuietHoursSettings`, not documented). `Unrestricted` is "Do not disturb" off; `PriorityOnly` is on: banners and sounds stay
//! quiet, the notifications still collect in the list. The change applies at once and Settings shows the same state.
//! (Writing `NOC_GLOBAL_SETTING_TOASTS_ENABLED` in the registry does not work: banners keep showing.)

use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, PCWSTR, PWSTR, w};

const CLSID_QUIET_HOURS: GUID = GUID::from_u128(0xf53321fa_34f8_4b7f_b9a3_361877cb94cf);
const OFF: PCWSTR = w!("Microsoft.QuietHoursProfile.Unrestricted");
const ON: PCWSTR = w!("Microsoft.QuietHoursProfile.PriorityOnly");

// only the first two methods of the table are declared: nothing past them is called
#[windows::core::interface("6bff4732-81ec-4ffb-ae67-b6c1bc29631f")]
unsafe trait IQuietHoursSettings: IUnknown {
    unsafe fn get_profile(&self, id: *mut PWSTR) -> HRESULT;
    unsafe fn set_profile(&self, id: PCWSTR) -> HRESULT;
}

/// Runs `f` with the settings object, with COM ready on this thread.
fn with_settings<T>(f: impl FnOnce(&IQuietHoursSettings) -> windows::core::Result<T>) -> windows::core::Result<T> {
    unsafe {
        // a thread that already has another apartment answers with an error: COM is ready there all the same
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = CoCreateInstance::<_, IQuietHoursSettings>(&CLSID_QUIET_HOURS, None, CLSCTX_LOCAL_SERVER).and_then(|s| f(&s));
        if init.is_ok() {
            CoUninitialize();
        }
        result
    }
}

/// One FIFO worker queue for all Do not disturb reads and writes in this process so rapid Start/Stop/Toggle calls
/// strictly execute in submission order and never race.
fn queue() -> &'static std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>> {
    static TX: std::sync::OnceLock<std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>> = std::sync::OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let _ = std::thread::Builder::new().name("rf-mute-queue".into()).spawn(move || {
            ON_QUEUE.with(|c| c.set(true));
            while let Ok(job) = rx.recv() {
                job();
            }
        });
        tx
    })
}

thread_local! {
    static ON_QUEUE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// How long a caller waits. Longer than a save waits for the settings file; a Windows that does not answer must not keep the Dock from
/// ending. The job itself still runs when its turn comes.
const WAIT: std::time::Duration = std::time::Duration::from_secs(6);

/// Runs `f` on the single ordered Do not disturb worker queue and waits for its result, `None` when it takes longer than [`WAIT`].
/// Safe to call re-entrantly from within a queued job (executes inline).
pub fn call<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    if ON_QUEUE.with(|c| c.get()) {
        return Some(f());
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    queue().send(Box::new(move || { let _ = tx.send(f()); })).ok()?;
    rx.recv_timeout(WAIT).ok()
}

fn read_banners_enabled() -> windows::core::Result<bool> {
    with_settings(|s| unsafe {
        let mut id = PWSTR::null();
        s.get_profile(&mut id).ok()?;
        let off = !id.is_null() && id.as_wide() == OFF.as_wide();
        CoTaskMemFree(Some(id.0 as *const _));
        Ok(off)
    })
}

/// Whether the banners show ("Do not disturb" off). `None` when Windows cannot be asked.
pub fn banners_enabled_checked() -> Option<bool> {
    call(|| read_banners_enabled().map_err(|e| log::warn!("toasts: cannot read Do not disturb: {e}")).ok()).flatten()
}

/// Whether the banners show ("Do not disturb" off). True when Windows cannot be asked.
pub fn banners_enabled() -> bool {
    banners_enabled_checked().unwrap_or(true)
}

/// Turns the banners on (`true`) or off (`false`). Returns whether they are as asked afterwards.
pub fn set_banners_enabled(on: bool) -> bool {
    set_banners_enabled_outcome(on) == SetOutcome::Applied
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetOutcome {
    Applied,
    Unverified,
    Rejected,
}

/// Changes the banner setting and distinguishes a rejected write from one that could not be confirmed.
pub fn set_banners_enabled_outcome(on: bool) -> SetOutcome {
    call(move || {
        let written = with_settings(|s| unsafe { s.set_profile(if on { OFF } else { ON }).ok() });
        verify_write(on, written, read_banners_enabled)
    })
    .unwrap_or(SetOutcome::Unverified)
}

fn verify_write(
    on: bool,
    written: windows::core::Result<()>,
    read_back: impl FnOnce() -> windows::core::Result<bool>,
) -> SetOutcome {
    if let Err(e) = written {
        log::warn!("toasts: cannot change Do not disturb: {e}");
        return SetOutcome::Rejected;
    }
    match read_back() {
        Ok(off) if off == on => SetOutcome::Applied,
        Ok(_) => SetOutcome::Rejected,
        Err(e) => {
            log::warn!("toasts: cannot verify Do not disturb: {e}");
            SetOutcome::Unverified
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SetOutcome, verify_write};
    use windows::Win32::Foundation::E_FAIL;

    #[test]
    fn write_outcome_distinguishes_rejection_from_missing_confirmation() {
        assert_eq!(verify_write(false, Ok(()), || Ok(false)), SetOutcome::Applied);
        assert_eq!(verify_write(false, Ok(()), || Ok(true)), SetOutcome::Rejected);
        assert_eq!(verify_write(false, Ok(()), || Err(E_FAIL.into())), SetOutcome::Unverified);
        assert_eq!(verify_write(false, Err(E_FAIL.into()), || panic!("rejected write")), SetOutcome::Rejected);
    }

    /// By hand, on a real desktop (it flips the switch for a moment and puts it back):
    /// `cargo test -p rf-win --lib toasts::mute -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn the_switch_reads_back_what_was_written_and_the_users_value_is_put_back() {
        let before = super::banners_enabled();
        assert!(super::set_banners_enabled(false));
        assert!(!super::banners_enabled());
        assert!(super::set_banners_enabled(true));
        assert!(super::banners_enabled());
        assert!(super::set_banners_enabled(before));
    }
}
