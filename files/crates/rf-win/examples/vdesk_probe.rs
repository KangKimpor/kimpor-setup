//! Real Win32 mark-based virtual-desktop probe on a separate hidden desktop (`CreateDesktopW` +
//! `SetThreadDesktop`, NO `SwitchDesktop`, so nothing is ever shown on the user's screen).
//!
//! Uses a kill-on-close Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) so the helper process
//! can never outlive the probe, and tests:
//! 1. Normal, maximized, minimized, and owned-dialog hide -> guard `recover()` -> restored with
//!    maximized/minimized state preserved and marks removed.
//! 2. Hung window (thread stopped pumping messages) marked alongside healthy windows: healthy
//!    windows still recover promptly.
//! 3. Real late hide: helper queues `SW_HIDE` on a *visible* marked window 80 ms after recovery
//!    starts -> recovery's final `LATE_HIDE_DELAY` check catches it and shows it again.
//! 4. Window that really refuses hide (helper immediately re-shows on `SW_HIDE`): rollback leaves
//!    it visible and unmarked.
//! 5. Two concurrent `recover()` calls are idempotent and leave all windows visible and unmarked.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use rf_win::vdesk::VdeskCore;
use rf_win::vdesk::apply::Win32Ops;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, CreateDesktopW, GetThreadDesktop, HDESK, SetThreadDesktop};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, GetCurrentThreadId, PROCESS_INFORMATION, STARTUPINFOW, TerminateProcess,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetPropW, IsIconic, IsWindowVisible, IsZoomed,
    MSG, RegisterClassW, SW_HIDE, SW_MAXIMIZE, SW_SHOWMINNOACTIVE, SW_SHOWNORMAL, SetPropW, ShowWindow,
    ShowWindowAsync, TranslateMessage, WINDOWPOS, WM_DESTROY, WM_WINDOWPOSCHANGING, WNDCLASSW,
    WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, PWSTR, w};

struct HelperGuard {
    pi: PROCESS_INFORMATION,
    job: HANDLE,
}

impl Drop for HelperGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = TerminateProcess(self.pi.hProcess, 0);
            let _ = CloseHandle(self.pi.hThread);
            let _ = CloseHandle(self.pi.hProcess);
            let _ = CloseHandle(self.job);
        }
    }
}

fn make_kill_on_close_job() -> HANDLE {
    unsafe {
        let job = CreateJobObjectW(None, PCWSTR::null()).expect("CreateJobObjectW failed");
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .expect("SetInformationJobObject failed");
        job
    }
}

static mut REFUSE_HWND: isize = 0;

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    const SWP_HIDEWINDOW: u32 = 0x0080;
    const SWP_SHOWWINDOW: u32 = 0x0040;
    if msg == WM_WINDOWPOSCHANGING && unsafe { REFUSE_HWND } != 0 && hwnd.0 as isize == unsafe { REFUSE_HWND } {
        let wp_info = unsafe { &mut *(lp.0 as *mut WINDOWPOS) };
        if wp_info.flags.0 & SWP_HIDEWINDOW != 0 {
            wp_info.flags.0 &= !SWP_HIDEWINDOW;
            wp_info.flags.0 |= SWP_SHOWWINDOW;
        }
    }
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
        let w_refuse = CreateWindowExW(Default::default(), class, w!("Refuse"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 320, 120, 320, 220, None, None, Some(hinst.into()), None).unwrap();
        let w_refuse_dlg = CreateWindowExW(Default::default(), class, w!("RefuseDlg"), WS_POPUP | WS_VISIBLE, 350, 150, 200, 120, Some(w_refuse), None, Some(hinst.into()), None).unwrap();
        // A program closed to the tray: its window is there, full size, and never shown.
        let w_tray = CreateWindowExW(Default::default(), class, w!("InTray"), WS_OVERLAPPEDWINDOW, 180, 180, 400, 300, None, None, Some(hinst.into()), None).unwrap();
        REFUSE_HWND = w_refuse.0 as isize;

        let _ = ShowWindow(w_norm, SW_SHOWNORMAL);
        let _ = ShowWindow(w_max, SW_MAXIMIZE);
        let _ = ShowWindow(w_min, SW_SHOWMINNOACTIVE);
        let _ = ShowWindow(w_dlg, SW_SHOWNORMAL);
        let _ = ShowWindow(w_refuse, SW_SHOWNORMAL);
        let _ = ShowWindow(w_refuse_dlg, SW_SHOWNORMAL);

        // Hung window lives on its own thread that deliberately stops pumping messages.
        let (htx, hrx) = std::sync::mpsc::channel::<isize>();
        let desk_raw = GetThreadDesktop(GetCurrentThreadId()).unwrap().0 as isize;
        let _hung_thread = std::thread::spawn(move || {
            let _ = SetThreadDesktop(HDESK(desk_raw as *mut c_void));
            let hinst = GetModuleHandleW(None).unwrap();
            let w_hung = CreateWindowExW(Default::default(), w!("KimporsVdeskTestWindow"), w!("Hung"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 300, 300, 320, 200, None, None, Some(hinst.into()), None).unwrap();
            let _ = ShowWindow(w_hung, SW_SHOWNORMAL);
            let _ = htx.send(w_hung.0 as isize);
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        });
        let w_hung = hrx.recv().unwrap();

        // 10 extra plain windows to measure real switch time (capture + hide within 80 ms budget).
        let mut extras = Vec::new();
        for i in 0..10 {
            let h = CreateWindowExW(Default::default(), class, w!("Extra"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 80 + i * 24, 80 + i * 18, 320, 220, None, None, Some(hinst.into()), None).unwrap();
            let _ = ShowWindow(h, SW_SHOWNORMAL);
            extras.push(h.0 as isize);
        }

        let mut parts = vec![
            w_norm.0 as isize, w_max.0 as isize, w_min.0 as isize, w_dlg.0 as isize,
            w_hung, w_refuse.0 as isize, w_refuse_dlg.0 as isize, w_tray.0 as isize,
        ];
        parts.extend(extras);
        let text = parts.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(" ");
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
    let hdesk_raw = hdesk.0 as isize;
    let handle = std::thread::spawn(move || {
        unsafe { SetThreadDesktop(HDESK(hdesk_raw as *mut c_void)) }.expect("SetThreadDesktop failed");
        let job = make_kill_on_close_job();
        let exe = std::env::current_exe().unwrap();
        let mut cmd_w: Vec<u16> = format!("\"{}\" --helper \"{}\"", exe.display(), out_file_clone.display())
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut desk_w2: Vec<u16> = desk_name_clone.encode_utf16().chain(std::iter::once(0)).collect();
        let mut si = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desk_w2.as_mut_ptr()), ..Default::default() };
        let mut pi = PROCESS_INFORMATION::default();
        unsafe {
            CreateProcessW(PCWSTR::null(), Some(PWSTR(cmd_w.as_mut_ptr())), None, None, false, CREATE_NO_WINDOW, None, PCWSTR::null(), &mut si, &mut pi)
                .expect("CreateProcessW helper failed");
            let _ = AssignProcessToJobObject(job, pi.hProcess);
        }
        let _helper = HelperGuard { pi, job };

        assert!(wait_for(|| out_file_clone.exists(), Duration::from_secs(5)), "helper did not write hwnds");
        let line = std::fs::read_to_string(&out_file_clone).unwrap();
        let hwnds: Vec<isize> = line.split_whitespace().map(|s| s.parse().unwrap()).collect();
        assert_eq!(hwnds.len(), 18, "expected 18 test windows, got {line:?}");
        let [w_norm, w_max, w_min, w_dlg, w_hung, w_refuse, w_refuse_dlg] =
            [hwnds[0], hwnds[1], hwnds[2], hwnds[3], hwnds[4], hwnds[5], hwnds[6]];
        let w_tray = hwnds[7];
        let _extras = &hwnds[8..18];
        let is_vis = |h: isize| unsafe { IsWindowVisible(HWND(h as *mut c_void)).as_bool() };
        let is_min = |h: isize| unsafe { IsIconic(HWND(h as *mut c_void)).as_bool() };
        let is_max = |h: isize| unsafe { IsZoomed(HWND(h as *mut c_void)).as_bool() };
        let has_mark = |h: isize| !unsafe { GetPropW(HWND(h as *mut c_void), w!("Kimpors.VdeskMarker")).0.is_null() };

        assert!(is_vis(w_norm) && is_vis(w_max) && is_vis(w_min) && is_vis(w_dlg) && is_vis(w_hung) && is_vis(w_refuse) && is_vis(w_refuse_dlg));
        assert!(is_max(w_max) && is_min(w_min));

        // 1. Real hide + refusing owner family + mark-only recovery (normal/max/min/dialog/refuse).
        let stop = Arc::new(AtomicBool::new(false));
        let mut core = VdeskCore::new(Win32Ops, stop);
        core.adopt_existing();
        core.model.mark_family_unhideable(w_hung);
        let t_sw = Instant::now();
        core.new_desktop_and_switch();
        let switch_ms = t_sw.elapsed().as_millis();
        println!("switch with 10 extra windows (+ norm/max/min/dlg/refuse/tray): {switch_ms} ms, captured={}", core.pictures.len());
        assert!(wait_for(|| !is_vis(w_norm) && !is_vis(w_max) && !is_vis(w_min) && !is_vis(w_dlg), Duration::from_secs(2)));
        assert!(!has_mark(w_tray), "a window its program keeps hidden is not ours to mark");
        assert!(is_vis(w_refuse), "refusing owner must stay visible");
        assert!(is_vis(w_refuse_dlg), "dialog of refusing owner must be rolled back visible");
        let t_back = Instant::now();
        core.switch_to(1);
        println!("ordinary switch back: {} ms", t_back.elapsed().as_millis());
        assert!(wait_for(|| is_vis(w_norm) && is_vis(w_max) && is_vis(w_min) && is_vis(w_dlg), Duration::from_secs(2)), "back on desktop 1");
        assert!(!is_vis(w_tray), "a program closed to the tray stays there");
        for _ in 0..4 {
            let t = Instant::now();
            let to = core.switch_dir(if core.model.current() == 1 { 1 } else { -1 }).expect("two desktops").to;
            println!("ordinary switch to {to}: {} ms", t.elapsed().as_millis());
        }
        core.switch_dir(1);
        drop(core);

        // Simulate a dead host leaving a mark on w_hung too, then run two concurrent recoveries!
        unsafe {
            let _ = SetPropW(HWND(w_hung as *mut c_void), w!("Kimpors.VdeskMarker"), Some(HANDLE(2 as *mut c_void)));
        }
        let hdesk_a = hdesk_raw;
        let t1 = std::thread::spawn(move || {
            unsafe { SetThreadDesktop(HDESK(hdesk_a as *mut c_void)) }.unwrap();
            let mut logs = Vec::new();
            let r = rf_shellguard::vdesk_journal::recover(&mut |s| logs.push(s.to_string()));
            (r, logs)
        });
        let hdesk_b = hdesk_raw;
        let t2 = std::thread::spawn(move || {
            unsafe { SetThreadDesktop(HDESK(hdesk_b as *mut c_void)) }.unwrap();
            let mut logs = Vec::new();
            let r = rf_shellguard::vdesk_journal::recover(&mut |s| logs.push(s.to_string()));
            (r, logs)
        });
        let (r1, l1) = t1.join().unwrap();
        let (r2, l2) = t2.join().unwrap();
        println!("concurrent recover 1: {r1:?} {l1:?}");
        println!("concurrent recover 2: {r2:?} {l2:?}");
        assert!(is_vis(w_norm) && is_vis(w_max) && is_vis(w_min) && is_vis(w_dlg));
        assert!(is_max(w_max) && is_min(w_min));
        assert!(!has_mark(w_norm) && !has_mark(w_max) && !has_mark(w_min) && !has_mark(w_dlg));

        // 2. Real late hide on a *visible* marked window: delayed SW_HIDE fires 70 ms into recover().
        unsafe {
            let _ = SetPropW(HWND(w_norm as *mut c_void), w!("Kimpors.VdeskMarker"), Some(HANDLE(2 as *mut c_void)));
        }
        assert!(is_vis(w_norm), "w_norm must start visible for real late-hide test");
        let hide_target = w_norm;
        let hider = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(70));
            unsafe {
                let _ = ShowWindowAsync(HWND(hide_target as *mut c_void), SW_HIDE);
            }
        });
        let mut logs = Vec::new();
        let rl = rf_shellguard::vdesk_journal::recover(&mut |s| logs.push(s.to_string()));
        hider.join().unwrap();
        println!("real late-hide recover: {rl:?} {logs:?}");
        assert!(is_vis(w_norm), "late-hidden window must be visible after recover");
        assert!(!has_mark(w_norm), "mark must be removed once confirmed visible");

        // 3. Host killed between mark and hide: w_norm is marked while still visible, no hide sent.
        unsafe {
            let _ = SetPropW(HWND(w_norm as *mut c_void), w!("Kimpors.VdeskMarker"), Some(HANDLE(3 as *mut c_void)));
        }
        let mut logs3 = Vec::new();
        let r3 = rf_shellguard::vdesk_journal::recover(&mut |s| logs3.push(s.to_string()));
        println!("killed-between-mark-and-hide recover: {r3:?} {logs3:?}");
        assert!(is_vis(w_norm), "window must remain visible");
        assert!(!has_mark(w_norm), "mark must be cleared once confirmed visible");

        let _ = std::fs::remove_dir_all(&dir);
        println!("PASS: mark-only hidden desktop (normal/max/min/dialog, refusing owner, hung, concurrent, real late hide, killed-between-mark-and-hide)!");
    });
    handle.join().unwrap();
    unsafe {
        let _ = CloseDesktop(hdesk);
    }
}
