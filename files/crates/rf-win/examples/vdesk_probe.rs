//! Real Win32 virtual-desktop test on a separate hidden desktop (`CreateDesktopW` +
//! `SetThreadDesktop`, NO `SwitchDesktop`, so nothing is ever shown on the user's screen).
//!
//! Creates a normal window, a maximized window, a minimized window, and an owned dialog inside a
//! helper child process (launched with `STARTUPINFOW.lpDesktop` set to the hidden desktop), runs
//! `VdeskCore` hide/show, simulates a killed host, and verifies `rf_shellguard::vdesk_journal::recover`
//! brings every window back with state preserved.

use std::ffi::c_void;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rf_win::vdesk::apply::Win32Ops;
use rf_win::vdesk::journal::{self, Journal};
use rf_win::vdesk::{VdeskCore, recover_journal_at_start};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, CreateDesktopW, SetThreadDesktop};
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW, TerminateProcess};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, IsIconic,
    IsWindowVisible, IsZoomed, MSG, RegisterClassW, SW_MAXIMIZE, SW_SHOWMINNOACTIVE, SW_SHOWNORMAL,
    ShowWindow, TranslateMessage, WM_DESTROY, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, PWSTR, w};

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

        let text = format!("{} {} {} {}", w_norm.0 as isize, w_max.0 as isize, w_min.0 as isize, w_dlg.0 as isize);
        let _ = std::fs::write(out_file, text);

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
        CreateDesktopW(
            PCWSTR(desk_w.as_ptr()),
            PCWSTR::null(),
            None,
            Default::default(),
            0x01FF, // DESKTOP_ALL (standard rights + desktop access)
            None,
        )
    }
    .expect("CreateDesktopW failed");

    let dir: PathBuf = std::env::temp_dir().join(format!("rf-vdesk-probe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out_file = dir.join("hwnds.txt");

    // Put our worker thread on the hidden desktop (NO SwitchDesktop!).
    let desk_name_clone = desk_name.clone();
    let out_file_clone = out_file.clone();
    let dir_clone = dir.clone();
    let hdesk_raw = hdesk.0 as isize;
    let handle = std::thread::spawn(move || {
        unsafe { SetThreadDesktop(windows::Win32::System::StationsAndDesktops::HDESK(hdesk_raw as *mut c_void)) }.expect("SetThreadDesktop failed");
        let exe = std::env::current_exe().unwrap();
        let mut cmd_w: Vec<u16> = format!("\"{}\" --helper \"{}\"", exe.display(), out_file_clone.display()).encode_utf16().chain(std::iter::once(0)).collect();
        let mut desk_w2: Vec<u16> = desk_name_clone.encode_utf16().chain(std::iter::once(0)).collect();
        let mut si = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desk_w2.as_mut_ptr()),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        unsafe {
            CreateProcessW(
                PCWSTR::null(),
                Some(PWSTR(cmd_w.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NO_WINDOW,
                None,
                PCWSTR::null(),
                &mut si,
                &mut pi,
            )
            .expect("CreateProcessW helper failed");
        }

        assert!(wait_for(|| out_file_clone.exists(), Duration::from_secs(5)), "helper did not write hwnds");
        let line = std::fs::read_to_string(&out_file_clone).unwrap();
        let hwnds: Vec<isize> = line.split_whitespace().map(|s| s.parse().unwrap()).collect();
        assert_eq!(hwnds.len(), 4, "expected 4 test windows, got {line:?}");
        let [w_norm, w_max, w_min, w_dlg] = [hwnds[0], hwnds[1], hwnds[2], hwnds[3]];
        let is_vis = |h: isize| unsafe { IsWindowVisible(HWND(h as *mut c_void)).as_bool() };
        let is_min = |h: isize| unsafe { IsIconic(HWND(h as *mut c_void)).as_bool() };
        let is_max = |h: isize| unsafe { IsZoomed(HWND(h as *mut c_void)).as_bool() };

        assert!(is_vis(w_norm) && is_vis(w_max) && is_vis(w_min) && is_vis(w_dlg));
        assert!(is_max(w_max), "w_max should start maximized");
        assert!(is_min(w_min), "w_min should start minimized");

        let jpath = journal::path_in(&dir_clone);

        // 1. Adopt windows, switch to Desktop 2 -> all 4 hidden and journaled.
        let mut core = VdeskCore::new(Win32Ops, jpath.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();
        assert!(wait_for(|| !is_vis(w_norm) && !is_vis(w_max) && !is_vis(w_min) && !is_vis(w_dlg), Duration::from_secs(2)), "all 4 windows should hide");
        let saved = Journal::load(&jpath);
        assert_eq!(saved.hidden.len(), 4, "journal must record all 4 hidden windows");
        assert!(saved.hidden.iter().all(|e| e.marker != 0 && !e.class.is_empty() && e.start != 0), "all entries need full identity + marker");

        // 2. Simulate killed host: drop `core` without restoring, then call shellguard's `recover`.
        drop(core);
        let mut logs = Vec::new();
        let rec = rf_shellguard::vdesk_journal::recover(&dir_clone, &mut |s| logs.push(s.to_string()));
        println!("guard recover: {rec:?} logs={logs:?}");
        assert_eq!(rec.shown, 4, "guard recover must restore all 4 windows");
        assert!(is_vis(w_norm) && is_vis(w_max) && is_vis(w_min) && is_vis(w_dlg));
        assert!(is_max(w_max), "maximized state must be preserved after guard recover");
        assert!(is_min(w_min), "minimized state must be preserved after guard recover");
        assert!(Journal::load(&jpath).hidden.is_empty());

        // 3. Hide again (windows adopted on current Desktop 2 -> switch to Desktop 1 hides them),
        //    simulate new host starting via `recover_journal_at_start`.
        let mut core2 = VdeskCore::new(Win32Ops, jpath.clone());
        core2.adopt_existing();
        core2.switch_to(1);
        assert!(wait_for(|| !is_vis(w_norm) && !is_vis(w_max) && !is_vis(w_min) && !is_vis(w_dlg), Duration::from_secs(2)));
        drop(core2);
        let n = recover_journal_at_start(&dir_clone);
        println!("new host recover: {n}");
        assert_eq!(n, 4, "new host must restore all 4 windows");
        assert!(is_vis(w_norm) && is_vis(w_max) && is_vis(w_min) && is_vis(w_dlg));
        assert!(is_max(w_max), "maximized state preserved");
        assert!(is_min(w_min), "minimized state preserved");

        unsafe {
            let _ = TerminateProcess(pi.hProcess, 0);
            let _ = windows::Win32::Foundation::CloseHandle(pi.hThread);
            let _ = windows::Win32::Foundation::CloseHandle(pi.hProcess);
        }
        let _ = std::fs::remove_dir_all(&dir_clone);
        println!("PASS: hidden desktop hide, journal, guard recover, new host recover, min/max/dialog preserved!");
    });
    handle.join().unwrap();
    unsafe {
        let _ = CloseDesktop(hdesk);
    }
}
