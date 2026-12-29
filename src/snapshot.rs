//! Offscreen test bench (`--features snapshot`).
//!
//! Runs the real `App` against a picture instead of the live desktop, feeds it synthetic input
//! with a fixed time step and writes composited frames. Nothing on the user's screen changes:
//! point KIMPOR_CONFIG_DIR at a config with `replace=0` and run with
//! `KIMPOR_SHOT_IN=desktop.bgra KIMPOR_SHOT_SIZE=1920x1200 KIMPOR_SHOT_OUT=dir`.

use crate::app::App;
use crate::capture::Job;
use crate::gfx::{Gpu, Shot};
use crate::wnd::{Event, HookKey, Id};
use std::env::var;
use windows::core::Result;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D11::*;

/// A still image standing in for the desktop.
pub struct Desktop {
    px: Vec<u8>,
    w: usize,
    h: usize,
}

impl Default for Desktop {
    fn default() -> Self {
        let size = var("KIMPOR_SHOT_SIZE").unwrap_or_default();
        let (w, h) = size.split_once('x').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))).unwrap_or((0, 0));
        let px = var("KIMPOR_SHOT_IN").ok().and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
        assert_eq!(px.len(), w * h * 4, "KIMPOR_SHOT_IN must be raw BGRA of KIMPOR_SHOT_SIZE");
        Self { px, w, h }
    }
}

impl Desktop {
    pub fn ready(&self) -> bool {
        self.w > 0
    }

    pub fn fill(&self, g: &Gpu, job: &mut Job) -> Result<()> {
        let (w, h) = (job.into.w as i32, job.into.h as i32);
        let mut crop = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let (sx, sy) = (x + job.at.left, y + job.at.top);
                if sx >= 0 && sy >= 0 && (sx as usize) < self.w && (sy as usize) < self.h {
                    let (d, s) = (((y * w + x) * 4) as usize, (sy as usize * self.w + sx as usize) * 4);
                    crop[d..d + 4].copy_from_slice(&self.px[s..s + 4]);
                }
            }
        }
        unsafe { g.live()?.ctx.UpdateSubresource(&job.into.panes(g)?.sharp.tex, 0, None::<*const D3D11_BOX>, crop.as_ptr().cast(), w as u32 * 4, 0) };
        job.finish(g)
    }

    /// Premultiplied "over", the same blend the compositor does.
    pub fn composite(&self, layers: &[(Shot, RECT)], file: &str) -> Result<()> {
        let mut out = self.px.clone();
        for (shot, at) in layers {
            let Some((px, w, h)) = shot.as_ref().map(|s| (&s.0, s.1, s.2)) else { continue };
            for y in 0..h {
                for x in 0..w {
                    let (dx, dy) = (x as i32 + at.left, y as i32 + at.top);
                    if dx < 0 || dy < 0 || dx as usize >= self.w || dy as usize >= self.h {
                        continue;
                    }
                    let (d, i) = ((dy as usize * self.w + dx as usize) * 4, (y * w + x) * 4);
                    let k = 255 - px[i + 3] as u32;
                    for c in 0..3 {
                        out[d + c] = (px[i + c] as u32 + (out[d + c] as u32 * k + 127) / 255).min(255) as u8;
                    }
                }
            }
        }
        std::fs::write(file, out).map_err(|_| E_FAIL.into())
    }
}

/// Measuring speed rather than looks: frames are not copied.
pub fn benching() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| var("KIMPOR_BENCH").is_ok())
}

const DT: f32 = 1.0 / 120.0;

/// Things that once went wrong.
fn regressions(app: &mut App) {
    let run = |app: &mut App, frames: usize| (0..frames).for_each(|_| _ = app.frame(DT));
    let (w, h) = app.size();
    // A menu opened over another one, and Control Center reopened while it is still fading out.
    app.handle(Event::RightUp(Id::DockInput, w * 0.40, h - 40.0));
    run(app, 30);
    let first = app.popups().0;
    app.handle(Event::RightUp(Id::DockInput, w * 0.55, h - 40.0));
    let second = app.popups().0;
    assert!(first.is_some() && second.is_some() && first != second, "second menu did not open: {first:?} {second:?}");
    app.handle(Event::Key(Id::Menu, 0x1b));
    run(app, 60);
    app.handle(Event::Hook(HookKey::ControlCenter));
    run(app, 60);
    app.handle(Event::Hook(HookKey::ControlCenter));
    run(app, 5);
    app.handle(Event::Hook(HookKey::ControlCenter));
    assert!(app.popups().1, "Control Center did not reopen");
    // The wheel right after edit mode, when the tile under the cursor no longer exists.
    let (x, y) = app.panel_point(0.5, 7.15);
    app.handle(Event::Down(Id::Panel, x, y));
    app.handle(Event::Up(Id::Panel, x, y));
    run(app, 60);
    let (x, y) = app.panel_point(0.05, 7.1);
    app.handle(Event::Move(Id::Panel, x, y));
    app.handle(Event::Key(Id::Panel, 0x1b));
    run(app, 60);
    app.handle(Event::Hook(HookKey::ControlCenter));
    run(app, 60);
    app.handle(Event::Wheel(Id::Panel, 0.0));
    app.handle(Event::Key(Id::Panel, 0x1b));
    run(app, 60);
    aside(app);
    launcher(app);
    switcher(app);
    println!("regressions ok");
}

/// Forwards, backwards, by mouse, and giving up. What it ends on is not brought to the front.
fn switcher(app: &mut App) {
    for back in [false, true, true, false, false] {
        app.handle(Event::Hook(HookKey::Switch(back)));
        for _ in 0..3 {
            std::thread::sleep(std::time::Duration::from_millis(15));
            app.frame(DT);
        }
    }
    if app.switching() {
        [(900.0, 600.0), (960.0, 600.0), (0.0, 0.0)].into_iter().for_each(|(x, y)| app.handle(Event::Move(Id::Switch, x, y)));
        app.handle(Event::Up(Id::Switch, 0.0, 0.0));
        assert!(app.switching(), "a click next to it is no choice");
    }
    app.handle(Event::Hook(HookKey::SwitchOff));
    (0..60).for_each(|_| _ = app.frame(DT));
    assert!(!app.switching(), "the switcher did not close");
}

/// Opens, searches, chooses with the keyboard and closes. Nothing gets started.
fn launcher(app: &mut App) {
    let run = |app: &mut App, frames: usize| (0..frames).for_each(|_| _ = app.frame(DT));
    app.handle(Event::Hook(HookKey::Launcher));
    run(app, 30);
    assert!(app.pad_open(), "the launcher did not open");
    "zzzqqq".chars().for_each(|c| app.handle(Event::Char(Id::Pad, c)));
    for k in [0x28, 0x27, 0x26, 0x25, 0x22, 0x21, 0x23, 0x24, 0x09] {
        app.handle(Event::Key(Id::Pad, k));
        run(app, 2);
    }
    app.handle(Event::Key(Id::Pad, 0x1b));
    run(app, 5);
    assert!(app.pad_open(), "the first Esc only clears the search");
    [0x23, 0x26, 0x22, 0x24].into_iter().for_each(|k| app.handle(Event::Key(Id::Pad, k)));
    app.handle(Event::Wheel(Id::Pad, -99.0));
    run(app, 60);
    app.handle(Event::Key(Id::Pad, 0x1b));
    run(app, 60);
    assert!(!app.pad_open(), "the launcher did not close");
}

/// Stepping aside for an app, and coming back at the edges of the screen.
fn aside(app: &mut App) {
    // Timers go by the clock, animations by the frame.
    let pass = |app: &mut App, ms: u64| (0..ms / 10).for_each(|_| {
        std::thread::sleep(std::time::Duration::from_millis(10));
        app.frame(DT);
        app.frame(DT);
    });
    let (w, h) = app.size();
    let away = |app: &mut App| app.handle(Event::Move(Id::Main, w * 0.5, h * 0.5));
    away(app);
    app.handle(Event::Leave(Id::DockInput));
    pass(app, 600);
    assert_eq!(app.in_view(), (true, true), "not there on the desktop");
    app.cover(true);
    pass(app, 700);
    assert_eq!(app.in_view(), (false, false), "in the way of an app");

    app.handle(Event::Move(Id::DockInput, w * 0.5, h - 1.0));
    app.frame(DT);
    app.handle(Event::Leave(Id::DockInput));
    away(app);
    pass(app, 200);
    assert_eq!(app.in_view(), (false, false), "answered to a pointer passing by");
    app.handle(Event::Move(Id::DockInput, w * 0.5, h - 1.0));
    pass(app, 500);
    assert_eq!(app.in_view(), (false, true), "the dock did not come");
    app.handle(Event::Leave(Id::DockInput));
    away(app);
    pass(app, 900);
    assert_eq!(app.in_view(), (false, false), "the dock did not leave");

    app.handle(Event::Move(Id::Edge, w * 0.5, 0.0));
    pass(app, 500);
    assert_eq!(app.in_view(), (true, false), "the bar did not come");
    pass(app, 1200);
    assert_eq!(app.in_view(), (true, false), "the bar left from under the pointer");
    app.handle(Event::Leave(Id::Bar));
    away(app);
    pass(app, 900);
    assert_eq!(app.in_view(), (false, false), "the bar did not leave");

    app.handle(Event::Hook(HookKey::ControlCenter));
    pass(app, 1200);
    assert_eq!((app.in_view().0, app.popups().1), (true, true), "Control Center without its bar");
    app.handle(Event::Key(Id::Panel, 0x1b));
    pass(app, 1000);
    assert_eq!(app.in_view(), (false, false), "the bar outstayed Control Center");
    app.cover(false);
    pass(app, 500);
    assert_eq!(app.in_view(), (true, true), "not back on the desktop");
}

/// Process memory snapshot from `K32GetProcessMemoryInfo` (no extra Cargo feature needed).
#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCountersEx {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
}

#[link(name = "kernel32")]
extern "system" {
    fn K32GetProcessMemoryInfo(process: windows::Win32::Foundation::HANDLE, counters: *mut ProcessMemoryCountersEx, cb: u32) -> i32;
}

fn memory_mb() -> (f64, f64, f64) {
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut c = ProcessMemoryCountersEx { cb: std::mem::size_of::<ProcessMemoryCountersEx>() as u32, ..Default::default() };
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) != 0 };
    if ok {
        let mb = 1024.0 * 1024.0;
        (c.working_set_size as f64 / mb, c.private_usage as f64 / mb, c.peak_working_set_size as f64 / mb)
    } else {
        (0.0, 0.0, 0.0)
    }
}

fn proc_cycles() -> u64 {
    use windows::Win32::System::Threading::GetCurrentProcess;
    use windows::Win32::System::WindowsProgramming::QueryProcessCycleTime;
    let mut c = 0;
    unsafe { QueryProcessCycleTime(GetCurrentProcess(), &mut c).unwrap() };
    c
}

/// Speed test (`KIMPOR_BENCH=1`): the same scripted input for every version, in CPU cycles.
fn bench(app: &mut App) {
    use std::time::Instant;
    let (w, h) = app.size();
    let run = |app: &mut App, name: &str, n: usize, step: &mut dyn FnMut(&mut App, usize)| {
        let (c, t) = (proc_cycles(), Instant::now());
        for i in 0..n {
            step(app, i);
        }
        println!("{name:28} {:8.0} kcycles  {:7.3} ms each", (proc_cycles() - c) as f64 / n as f64 / 1e3, t.elapsed().as_secs_f64() * 1e3 / n as f64);
    };
    let wait = crate::next_refresh;
    run(app, "warm up", 60, &mut |a, _| { wait(); a.frame(1.0 / 165.0); });
    let (ws, priv_, peak) = memory_mb();
    println!("{:28} {:6.2} MB ws  {:6.2} MB priv  {:6.2} MB peak", "memory (after warm up)", ws, priv_, peak);
    run(app, "sweeping the dock", 500, &mut |a, i| {
        wait();
        a.handle(Event::Move(Id::DockInput, w * (0.5 + 0.17 * (i as f32 * 0.03).sin()), h - 40.0));
        a.frame(1.0 / 165.0);
    });
    a_rest(app);
    run(app, "nothing to do", 300, &mut |a, _| { wait(); a.frame(1.0 / 165.0); });
    run(app, "open + close Control Center", 6, &mut |a, _| {
        for _ in 0..2 {
            a.handle(Event::Hook(HookKey::ControlCenter));
            for _ in 0..60 { wait(); a.frame(1.0 / 165.0); }
        }
    });
    let (ws, priv_, peak) = memory_mb();
    println!("{:28} {:6.2} MB ws  {:6.2} MB priv  {:6.2} MB peak", "memory (after CC)", ws, priv_, peak);
    a_rest(app);
    run(app, "open + close menu", 6, &mut |a, _| {
        a.handle(Event::RightUp(Id::DockInput, w * 0.40, h - 40.0));
        for _ in 0..30 { wait(); a.frame(1.0 / 165.0); }
        a.handle(Event::Key(Id::Menu, 0x1b));
        for _ in 0..30 { wait(); a.frame(1.0 / 165.0); }
    });
    a_rest(app);
    run(app, "open + close launcher", 6, &mut |a, _| {
        for _ in 0..2 {
            a.handle(Event::Hook(HookKey::Launcher));
            for _ in 0..60 { wait(); a.frame(1.0 / 165.0); }
        }
    });
    a_rest(app);
    run(app, "open + close switcher", 6, &mut |a, _| {
        a.handle(Event::Hook(HookKey::Switch(false)));
        for _ in 0..60 { wait(); a.frame(1.0 / 165.0); }
        a.handle(Event::Hook(HookKey::SwitchOff));
        for _ in 0..60 { wait(); a.frame(1.0 / 165.0); }
    });
    let (ws, priv_, peak) = memory_mb();
    println!("{:28} {:6.2} MB ws  {:6.2} MB priv  {:6.2} MB peak", "memory (end)", ws, priv_, peak);
}

fn a_rest(app: &mut App) {
    app.handle(Event::Leave(Id::DockInput));
    for _ in 0..90 {
        app.frame(1.0 / 165.0);
    }
}

pub fn run(started: std::time::Instant) -> Result<()> {
    let dir = var("KIMPOR_SHOT_OUT").unwrap_or_else(|_| ".".into());
    // Without settings of its own it would take over the desktop of whoever runs it.
    assert!(var("KIMPOR_CONFIG_DIR").is_ok(), "KIMPOR_CONFIG_DIR is not set");
    let (c0, t0) = (proc_cycles(), std::time::Instant::now());
    let mut app = App::new(false)?;
    let (c_new, t_new) = (proc_cycles(), t0.elapsed().as_secs_f64() * 1e3);
    if benching() {
        let t_proc_new = started.elapsed().as_secs_f64() * 1e3;
        let _ = app.frame(DT);
        let (c_first, t_first) = (proc_cycles(), started.elapsed().as_secs_f64() * 1e3);
        let (ws, priv_, peak) = memory_mb();
        println!("{:28} {:8.0} kcycles  {:7.3} ms", "startup (App::new)", (c_new - c0) as f64 / 1e3, t_new);
        println!("{:28} {:8.0} kcycles  {:7.3} ms", "startup (proc->App::new)", c_new as f64 / 1e3, t_proc_new);
        println!("{:28} {:8.0} kcycles  {:7.3} ms", "startup (proc->first frame)", c_first as f64 / 1e3, t_first);
        println!("{:28} {:6.2} MB ws  {:6.2} MB priv  {:6.2} MB peak", "memory (startup)", ws, priv_, peak);
    }
    let settle = |app: &mut App, frames: usize| {
        for _ in 0..frames {
            app.frame(DT);
        }
    };
    // A launch with --settings asks for the menu before the first frame.
    app.handle(Event::ShowSettings);
    // Icons and system state arrive from other threads.
    for _ in 0..60 {
        app.frame(DT);
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(app.popups().0.is_some(), "the settings menu did not open on request");
    app.composite(&format!("{dir}/menu-asked.bgra"))?;
    app.handle(Event::Key(Id::Menu, 0x1b));
    let save = |app: &App, name: &str| app.composite(&format!("{dir}/{name}.bgra"));
    settle(&mut app, 60);
    if var("KIMPOR_BENCH").is_ok() {
        bench(&mut app);
        app.shutdown();
        return Ok(());
    }
    save(&app, "dock-rest")?;

    let (w, h) = app.size();
    for (name, f) in [("dock-hover", 0.50), ("dock-hover-left", 0.40)] {
        app.handle(Event::Move(Id::DockInput, w * f, h - 40.0));
        settle(&mut app, 60);
        save(&app, name)?;
    }
    app.handle(Event::RightUp(Id::DockInput, w * 0.40, h - 40.0));
    settle(&mut app, 60);
    save(&app, "menu-app")?;
    app.handle(Event::Down(Id::Menu, 5.0, 5.0));
    app.handle(Event::Leave(Id::DockInput));
    settle(&mut app, 60);

    app.handle(Event::Hook(HookKey::ControlCenter));
    let mut at = 0;
    for ms in [50, 100, 150, 220, 320] {
        let frame = ms * 120 / 1000;
        settle(&mut app, frame - at);
        at = frame;
        save(&app, &format!("panel-{ms:03}ms"))?;
    }
    settle(&mut app, 120);
    std::thread::sleep(std::time::Duration::from_millis(1500));
    settle(&mut app, 60);
    save(&app, "panel")?;
    let (x, y) = app.panel_point(0.55, 6.55);
    app.handle(Event::Down(Id::Panel, x, y));
    settle(&mut app, 30);
    save(&app, "panel-drag")?;
    app.handle(Event::Up(Id::Panel, x, y));
    let (x, y) = app.panel_point(0.5, 7.15);
    app.handle(Event::Down(Id::Panel, x, y));
    app.handle(Event::Up(Id::Panel, x, y));
    settle(&mut app, 120);
    save(&app, "panel-edit")?;
    app.handle(Event::Key(Id::Panel, 0x1b));
    settle(&mut app, 60);
    app.handle(Event::RightUp(Id::Bar, 200.0, 10.0));
    settle(&mut app, 60);
    save(&app, "menu-settings")?;
    app.clear_icons();
    for _ in 0..60 {
        app.frame(DT);
        std::thread::sleep(std::time::Duration::from_millis(16));
    }
    save(&app, "dock-clear")?;
    app.clear_icons();
    app.handle(Event::Key(Id::Menu, 0x1b));
    app.handle(Event::Leave(Id::DockInput));
    app.cover(true);
    let wait = |app: &mut App, n: usize| (0..n).for_each(|_| {
        std::thread::sleep(std::time::Duration::from_millis(8));
        app.frame(DT);
    });
    wait(&mut app, 100);
    app.handle(Event::Move(Id::DockInput, w * 0.5, h - 1.0));
    wait(&mut app, 16);
    save(&app, "aside-dock-coming")?;
    wait(&mut app, 60);
    app.handle(Event::Move(Id::Edge, w * 0.5, 0.0));
    wait(&mut app, 60);
    save(&app, "aside-both")?;
    app.handle(Event::Hook(HookKey::Launcher));
    wait(&mut app, 90);
    save(&app, "pad")?;
    app.handle(Event::Wheel(Id::Pad, -3.0));
    wait(&mut app, 60);
    save(&app, "pad-scrolled")?;
    "co".chars().for_each(|c| app.handle(Event::Char(Id::Pad, c)));
    wait(&mut app, 60);
    save(&app, "pad-search")?;
    app.handle(Event::Hook(HookKey::Launcher));
    wait(&mut app, 60);
    app.handle(Event::Hook(HookKey::Switch(false)));
    wait(&mut app, 90);
    save(&app, "switch")?;
    app.handle(Event::Hook(HookKey::SwitchOff));
    wait(&mut app, 60);
    app.cover(false);
    regressions(&mut app);
    app.shutdown();
    Ok(())
}
