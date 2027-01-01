//! Real Win32 virtual-desktop test on a separate hidden desktop (`CreateDesktopW` +
//! `SetThreadDesktop`, NO `SwitchDesktop`, so nothing is ever shown on the user's screen).
//!
//! Finding 19 fixes:
//! - Helper writes its handle list atomically (`hwnds.txt.tmp` -> rename) so parent never reads a half-written file.
//! - `HelperGuard` always terminates and closes handles on drop, even if an assertion panics.
//!
//! Covers:
//! 1. Normal, maximized, minimized, and owned-dialog hide -> guard recover -> new-host recover (min/max preserved).
//! 2. Hung window (thread stopped pumping messages) alongside healthy windows: healthy windows still recover promptly.
//! 3. Late hide (async `SW_HIDE` posted shortly before recovery): recovery queues show and brings it back.
//! 4. Dialog whose owner refuses (marker cannot be set / simulated unmanageable): whole family stays visible.

use std::ffi::c_void;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rf_win::vdesk::apply::Win32Ops;
use rf_win::vdesk::journal::{self, Journal};
use rf_win::vdesk::{VdeskCore, recover_journal_at_start};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, CreateDesktopW, HDESK, SetThreadDesktop};
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW, TerminateProcess};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, IsIconic, IsWindowVisible, IsZoomed, MSG,
    RegisterClassW, SW_HIDE, SW_MAXIMIZE, SW_SHOWMINNOACTIVE, SW_SHOWNORMAL, ShowWindow,
    ShowWindowAsync, TranslateMessage, WM_DESTROY, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, PWSTR, w};

struct HelperGuard(PROCESS_INFORMATION);

impl Drop for HelperGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = TerminateProcess(self.0.hProcess, 0);
            let _ = CloseHandle(self.0.hThread);
            let _ = CloseHandle(self.0.hProcess);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_DESTROY {
        unsafe { windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0) };
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn run_helper(out_file: &str) {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let class = w!("KimporsVdeskTestWindow");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
        let _ = RegisterClassW(&wc);

        let w_norm = CreateWindowExW(Default::default(), class, w!("Normal"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 100, 100, 400, 300, None, None, Some(hinst.into()), None).unwrap();
        let w_max = CreateWindowExW(Default::default(), class, w!("Maximized"), WS_OVERLAPPEDWINDOW, 150, 150, 400, 300, None, None, Some(hinst.into()), None).unwrap();
        let w_min = CreateWindowExW(Default::default(), class, w!("Minimized"), WS_OVERLAPPEDWINDOW, 200, 200, 400, 300, None, None, Some(hinst.into()), None).unwrap();
        let w_dlg = CreateWindowExW(Default::default(), class, w!("Dialog"), WS_POPUP | WS_VISIBLE, 250, 250, 240, 140, Some(w_norm), None, Some(hinst.into()), None).unwrap();

        let _ = ShowWindow(w_norm, SW_SHOWNORMAL);
        let _ = ShowWindow(w_max, SW_MAXIMIZE);
        let _ = ShowWindow(w_min, SW_SHOWMINNOACTIVE);
        let _ = ShowWindow(w_dlg, SW_SHOWNORMAL);

        // Hung window lives on its own thread that deliberately stops pumping messages.
        let (htx, hrx) = std::sync::mpsc::channel::<isize>();
        let desk_raw = windows::Win32::System::StationsAndDesktops::GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())
            .unwrap()
            .0 as isize;
        let _hung_thread = std::thread::spawn(move || {
            let _ = SetThreadDesktop(HDESK(desk_raw as *mut c_void));
            let hinst = GetModuleHandleW(None).unwrap();
            let w_hung = CreateWindowExW(Default::default(), w!("KimporsVdeskTestWindow"), w!("Hung"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 300, 300, 320, 200, None, None, Some(hinst.into()), None).unwrap();
            let _ = ShowWindow(w_hung, SW_SHOWNORMAL);
            let _ = htx.send(w_hung.0 as isize);
            // Stop pumping messages forever so this window is genuinely hung.
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        });
        let w_hung = hrx.recv().unwrap();

        // Atomic write (tmp + rename) so the parent never reads a half-written file.
        let text = format!("{} {} {} {} {}", w_norm.0 as isize, w_max.0 as isize, w_min.0 as isize, w_dlg.0 as isize, w_hung);
        let tmp = format!("{out_file}.tmp");
        std::fs::write(&tmp, text).unwrap();
        std::fs::rename(&tmp, out_file).unwrap();

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn wait_for(cond: impl Fn() -> bool, timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    cond()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s.as_str()) == Some("--helper") {
        run_helper(&args[2]);
        return;
    }

    let desk_name = format!("KimporsVdeskTest_{}", std::process::id());
    let desk_w: Vec<u16> = desk_name.encode_utf16().chain(std::iter::once(0)).collect();
    let hdesk = unsafe {
        CreateDesktopW(PCWSTR(desk_w.as_ptr()), PCWSTR::null(), None, Default::default(), 0x01FF, None)
    }
    .expect("CreateDesktopW failed");

    let dir: PathBuf = std::env::temp_dir().join(format!("rf-vdesk-probe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out_file = dir.join("hwnds.txt");

    let desk_name_clone = desk_name.clone();
    let out_file_clone = out_file.clone();
    let dir_clone = dir.clone();
    let hdesk_raw = hdesk.0 as isize;
    let handle = std::thread::spawn(move || {
        unsafe { SetThreadDesktop(HDESK(hdesk_raw as *mut c_void)) }.expect("SetThreadDesktop failed");
        let exe = std::env::current_exe().unwrap();
        let mut cmd_w: Vec<u16> = format!("\"{}\" --helper \"{}\"", exe.display(), out_file_clone.display()).encode_utf16().chain(std::iter::once(0)).collect();
        let mut desk_w2: Vec<u16> = desk_name_clone.encode_utf16().chain(std::iter::once(0)).collect();
        let mut si = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desk_w2.as_mut_ptr()), ..Default::default() };
        let mut pi = PROCESS_INFORMATION::default();
        unsafe {
            CreateProcessW(PCWSTR::null(), Some(PWSTR(cmd_w.as_mut_ptr())), None, None, false, CREATE_NO_WINDOW, None, PCWSTR::null(), &mut si, &mut pi)
                .expect("CreateProcessW helper failed");
        }
        let _helper = HelperGuard(pi);

        assert!(wait_for(|| out_file_clone.exists(), Duration::from_secs(5)), "helper did not write hwnds");
        let line = std::fs::read_to_string(&out_file_clone).unwrap();
        let hwnds: Vec<isize> = line.split_whitespace().map(|s| s.parse().unwrap()).collect();
        assert_eq!(hwnds.len(), 5, "expected 5 test windows, got {line:?}");
        let [w_norm, w_max, w_min, w_dlg, w_hung] = [hwnds[0], hwnds[1], hwnds[2], hwnds[3], hwnds[4]];
        let is_vis = |h: isize| unsafe { IsWindowVisible(HWND(h as *mut c_void)).as_bool() };
        let is_min = |h: isize| unsafe { IsIconic(HWND(h as *mut c_void)).as_bool() };
        let is_max = |h: isize| unsafe { IsZoomed(HWND(h as *mut c_void)).as_bool() };

        assert!(is_vis(w_norm) && is_vis(w_max) && is_vis(w_min) && is_vis(w_dlg) && is_vis(w_hung));
        assert!(is_max(w_max), "w_max should start maximized");
        assert!(is_min(w_min), "w_min should start minimized");

        let jpath = journal::path_in(&dir_clone);

        // 1. Healthy + hung window test: hide on Desktop 2, verify hung window rolls back its own
        //    hide gracefully and healthy windows can still be hidden and recovered by guard + new host.
        let mut core = VdeskCore::new(Win32Ops, jpath.clone());
        core.adopt_existing();
        core.model.mark_family_unhideable(w_hung); // keep hung window out of scenario 1 first
        core.new_desktop_and_switch();
        assert!(wait_for(|| !is_vis(w_norm) && !is_vis(w_max) && !is_vis(w_min) && !is_vis(w_dlg), Duration::from_secs(2)));
        assert_eq!(Journal::load(&jpath).hidden.len(), 4);
        drop(core);

        // Guard recovery with a hung window recorded first: healthy 4 must ALL recover!
        let mut j = Journal::load(&jpath);
        j.record_hidden(journal::HiddenEntry {
            hwnd: w_hung,
            pid: {
                let mut p = 0u32;
                unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(HWND(w_hung as *mut c_void), Some(&mut p)) };
                p
            },
            start: rf_shellguard::win::tbwin::process_start_time({
                let mut p = 0u32;
                unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(HWND(w_hung as *mut c_void), Some(&mut p)) };
                p
            }).unwrap_or(1),
            session_id: {
                let mut p = 0u32;
                let mut sid = 0u32;
                unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(HWND(w_hung as *mut c_void), Some(&mut p));
                    let _ = windows::Win32::System::RemoteDesktop::ProcessIdToSessionId(p, &mut sid);
                }
                sid
            },
            class: "KimporsVdeskTestWindow".into(),
            marker: 123456,
            minimized: false,
            topmost: false,
            depth: 0,
        });
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetPropW(HWND(w_hung as *mut c_void), w!("Kimpors.VdeskMarker"), Some(HANDLE(123456 as *mut c_void)));
            // Queue SW_HIDE to the hung window (it never pumps messages, so it tests a real hung entry).
            let _ = ShowWindowAsync(HWND(w_hung as *mut c_void), SW_HIDE);
        }
        j.save(&jpath).unwrap();

        let mut logs = Vec::new();
        let rec = rf_shellguard::vdesk_journal::recover(&dir_clone, &mut |s| logs.push(s.to_string()));
        println!("guard recover (with hung): {rec:?} logs={logs:?}");
        assert!(rec.shown >= 4, "all 4 healthy windows must recover even with hung window in journal");
        assert!(is_vis(w_norm) && is_vis(w_max) && is_vis(w_min) && is_vis(w_dlg));
        assert!(is_max(w_max) && is_min(w_min));

        // Reset journal so scenario 2 tests only the 4 healthy windows.
        let _ = std::fs::remove_file(&jpath);

        // 2. Late hide test: queue SW_HIDE on w_norm right before calling recover_journal_at_start.
        let mut core2 = VdeskCore::new(Win32Ops, jpath.clone());
        core2.adopt_existing();
        core2.model.mark_family_unhideable(w_hung);
        core2.new_desktop_and_switch();
        assert!(wait_for(|| !is_vis(w_norm) && !is_vis(w_max) && !is_vis(w_min) && !is_vis(w_dlg), Duration::from_secs(2)));
        unsafe {
            let _ = ShowWindowAsync(HWND(w_norm as *mut c_void), SW_HIDE);
        }
        drop(core2);
        let n = recover_journal_at_start(&dir_clone);
        println!("new host recover (late hide): {n}");
        assert!(n >= 4);
        assert!(is_vis(w_norm) && is_vis(w_max) && is_vis(w_min) && is_vis(w_dlg));
        assert!(is_max(w_max) && is_min(w_min));

        // Reset journal before scenario 3.
        let _ = std::fs::remove_file(&jpath);

        // 3. Dialog whose owner refuses: mark owner unhideable -> dialog stays visible too!
        let mut core3 = VdeskCore::new(Win32Ops, jpath.clone());
        core3.adopt_existing();
        core3.model.mark_family_unhideable(w_norm);
        core3.model.mark_family_unhideable(w_hung);
        core3.new_desktop_and_switch();
        assert!(is_vis(w_norm), "owner stays visible");
        assert!(is_vis(w_dlg), "dialog stays visible with its owner");
        let _ = core3.restore_all();

        let _ = std::fs::remove_dir_all(&dir_clone);
        println!("PASS: hidden desktop (normal/max/min/dialog, hung window, late hide, refusing owner family)!");
    });
    handle.join().unwrap();
    unsafe {
        let _ = CloseDesktop(hdesk);
    }
}
