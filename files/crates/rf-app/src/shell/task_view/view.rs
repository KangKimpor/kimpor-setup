//! Full-screen Windows 11-style Task View overlay (one window per monitor).
//!
//! Draws over a dimmed blur of the wallpaper, renders live DWM thumbnails of the current (or
//! hovered) desktop's windows laid out in aspect-preserving rows with icon/title/close above each
//! picture, and draws the bottom desktop strip on the primary monitor with small live previews,
//! inline rename, close button, drag-to-move/reorder, and "New desktop".

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::*;
use rf_ui::FluentBuilder as _;
use rf_ui::IconName as L;
use rf_win::dock::icons::icon_bgra_chain;
use rf_win::dock::layout::Rect;
use rf_win::dock::winops::{WinRef, close_window_any_desktop, same_window};
use rf_win::switcher::SwitchItem;
use rf_win::switcher::thumbs::{Dwm, Picture, ThumbSet};
use rf_win::vdesk::model::Desktop;
use rf_win::vdesk::{self, Snapshot};

use super::layout::{self, MonitorLayout};
use crate::fluent_menu::{self, Item, Menu, MenuIcon};
use crate::t;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusRow {
    Windows,
    Desktops,
}

#[derive(Clone, Debug)]
enum DragState {
    Window { hwnd: isize },
    Desktop { id: u64 },
}

/// Why Task View is closing (Finding 11).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    /// User chose a window card (switch to its desktop if needed, then activate it).
    ActivateWindow(WinRef),
    /// User pressed Escape or clicked the empty backdrop (restore the window that had focus).
    CancelRestorePrevious,
    /// User switched to another desktop (never steal focus back to the previous desktop!).
    SwitchDesktop,
}

/// Finding 11: only cancelling (Escape / backdrop click) restores the previously focused window.
pub fn should_restore_previous_fg(reason: CloseReason) -> bool {
    matches!(reason, CloseReason::CancelRestorePrevious)
}

/// M9: remove a card only after the window is confirmed gone (never on a cancelled "Save?" prompt).
pub fn should_remove_card_after_close(window_still_exists: bool) -> bool {
    !window_still_exists
}

/// One window shown in Task View, enriched with its real screen rect for the 200 ms glide motion.
#[derive(Clone, Debug)]
pub struct CardEntry {
    pub item: SwitchItem,
    pub real_rect: Rect,
    pub source_size: Option<(i32, i32)>,
    /// Optional synthetic card tint used ONLY by `--task-view-preview` so no real user windows are touched.
    pub preview_accent: Option<(u32, &'static str)>,
    /// Optional synthetic kept picture used ONLY by `--task-view-preview` (BGRA RenderImage).
    pub preview_picture: Option<Arc<RenderImage>>,
}

pub struct TaskView {
    hwnd: isize,
    wid: WindowId,
    monitor_rect: Rect,
    work_rect: Rect,
    scale: f32,
    primary: bool,
    dark: bool,
    animations: bool,
    previous_fg: isize,
    blurred_wall: Option<Arc<RenderImage>>,
    /// All known windows (for switching/previewing other desktops on hover).
    all_windows: Vec<CardEntry>,
    /// Windows currently displayed in the grid (current desktop or hovered desktop preview).
    shown_windows: Vec<CardEntry>,
    desktops: Vec<Desktop>,
    current_desktop: u64,
    preview_desktop: Option<u64>,
    window_desktops: HashMap<isize, Option<u64>>,
    hidden_hwnds: HashSet<isize>,
    mru: HashMap<u64, Vec<isize>>,
    kept_pictures: HashMap<isize, DrawnPicture>,
    layout: MonitorLayout,
    thumbs: Option<ThumbSet<Dwm>>,
    pictures: Vec<Picture>,
    desk_thumbs: Option<ThumbSet<Dwm>>,
    icons: HashMap<String, Arc<RenderImage>>,
    focus_row: FocusRow,
    focus_win: usize,
    focus_desk: usize,
    hovered_win: Option<usize>,
    hovered_desk: Option<usize>,
    renaming: Option<(u64, String)>,
    drag: Option<DragState>,
    drop_desk: Option<usize>,
    opened_at: Instant,
    closing_at: Option<Instant>,
    /// Reason for closing (Finding 11: only `CancelRestorePrevious` restores `previous_fg`).
    closing_reason: Option<CloseReason>,
    closing_from: f32,
    last_thumb_rects: Vec<Rect>,
    _motion: Option<Task<()>>,
    /// Only used when previewing a synthetic test set (never touches real user windows).
    preview_only: bool,
    focus: FocusHandle,
}

fn to_render_image(b: rf_win::thumbs::Bgra) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(b.width, b.height, b.data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

fn window_rect(hwnd: isize) -> Rect {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let mut r = RECT::default();
    if hwnd != 0 && unsafe { GetWindowRect(HWND(hwnd as *mut _), &mut r) }.is_ok() {
        Rect::new(r.left, r.top, r.right, r.bottom)
    } else {
        Rect::from_xywh(100, 100, 640, 400)
    }
}

fn filter_for_desktop(
    all: &[CardEntry],
    window_desktops: &HashMap<isize, Option<u64>>,
    desk_id: u64,
) -> Vec<CardEntry> {
    all.iter()
        .filter(|e| match window_desktops.get(&e.item.hwnd) {
            Some(Some(d)) => *d == desk_id,
            Some(None) => true,
            None => true,
        })
        .cloned()
        .collect()
}

fn kept_to_render_image(p: &rf_win::vdesk::KeptPicture) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(p.width, p.height, p.bgra.to_vec())?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

/// A kept picture as it is drawn, with the pixels it was made from.
type DrawnPicture = (Arc<[u8]>, Arc<RenderImage>);

/// The kept pictures, ready to draw. One that `had` already holds is taken from there: a new image goes to the graphics card again and
/// stays there until the window closes.
fn load_kept_pictures(had: &HashMap<isize, DrawnPicture>) -> HashMap<isize, DrawnPicture> {
    vdesk::pictures()
        .into_iter()
        .filter_map(|(h, pic)| {
            if let Some(same) = had.get(&h).filter(|(from, _)| Arc::ptr_eq(from, &pic.bgra)) {
                return Some((h, same.clone()));
            }
            kept_to_render_image(&pic).map(|img| (h, (pic.bgra, img)))
        })
        .collect()
}

/// Orders windows on `desk_id` in MRU order (front first), takes the first 4, and returns them
/// back-to-front so the front-most window is drawn last (on top).
pub fn strip_order_back_to_front(candidates: &[isize], mru: Option<&[isize]>) -> Vec<isize> {
    let mut ordered = candidates.to_vec();
    if let Some(order) = mru {
        ordered.sort_by_key(|h| order.iter().position(|x| x == h).unwrap_or(usize::MAX));
    }
    ordered.truncate(4);
    ordered.reverse();
    ordered
}

fn desktop_window_rects<'a>(
    desktop: &Desktop,
    all: &'a [CardEntry],
    window_desktops: &HashMap<isize, Option<u64>>,
    mru: &HashMap<u64, Vec<isize>>,
    mon_rect: Rect,
    thumb_slot: Rect,
) -> Vec<(&'a CardEntry, Rect)> {
    let mw = mon_rect.width().max(1) as f32;
    let mh = mon_rect.height().max(1) as f32;
    let mut by_hwnd: HashMap<isize, &CardEntry> = HashMap::new();
    let mut candidates = Vec::new();
    for e in all {
        let on_desk = match window_desktops.get(&e.item.hwnd) {
            Some(Some(d)) => *d == desktop.id,
            Some(None) | None => true,
        };
        if !on_desk {
            continue;
        }
        by_hwnd.insert(e.item.hwnd, e);
        candidates.push(e.item.hwnd);
    }
    let chosen = strip_order_back_to_front(&candidates, mru.get(&desktop.id).map(Vec::as_slice));
    chosen
        .into_iter()
        .filter_map(|h| {
            let e = *by_hwnd.get(&h)?;
            let rr = e.real_rect;
            let rx0 = ((rr.left - mon_rect.left) as f32 / mw).clamp(0.0, 0.92);
            let ry0 = ((rr.top - mon_rect.top) as f32 / mh).clamp(0.0, 0.92);
            let rx1 = ((rr.right - mon_rect.left) as f32 / mw).clamp(rx0 + 0.08, 1.0);
            let ry1 = ((rr.bottom - mon_rect.top) as f32 / mh).clamp(ry0 + 0.08, 1.0);
            let boxr = Rect::new(
                thumb_slot.left + (rx0 * thumb_slot.width() as f32).round() as i32,
                thumb_slot.top + (ry0 * thumb_slot.height() as f32).round() as i32,
                thumb_slot.left + (rx1 * thumb_slot.width() as f32).round() as i32,
                thumb_slot.top + (ry1 * thumb_slot.height() as f32).round() as i32,
            );
            Some((e, boxr))
        })
        .collect()
}

impl TaskView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        monitor_rect: Rect,
        work_rect: Rect,
        scale: f32,
        primary: bool,
        dark: bool,
        previous_fg: isize,
        all_windows: Vec<CardEntry>,
        snap: Snapshot,
        blurred_wall: Option<Arc<RenderImage>>,
        preview_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let hwnd = {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            match window.window_handle().ok().map(|w| w.as_raw()) {
                Some(RawWindowHandle::Win32(h)) => h.hwnd.get(),
                _ => 0,
            }
        };
        let window_id = Window::window_handle(window).window_id();

        let window_desktops: HashMap<isize, Option<u64>> = snap.window_desktops.into_iter().collect();
        let hidden_hwnds: HashSet<isize> = snap.hidden.into_iter().collect();
        let mru: HashMap<u64, Vec<isize>> = snap.mru.into_iter().collect();
        let kept_pictures = if preview_only { HashMap::new() } else { load_kept_pictures(&HashMap::new()) };
        let shown_windows = filter_for_desktop(&all_windows, &window_desktops, snap.current);
        let sizes: Vec<Option<(i32, i32)>> = shown_windows.iter().map(|e| e.source_size).collect();
        let layout = layout::plan(monitor_rect.width(), monitor_rect.height(), scale, &sizes, snap.desktops.len(), primary);

        let focus_desk = snap.desktops.iter().position(|d| d.id == snap.current).unwrap_or(0);
        let animations = rf_win::sysparams::client_area_animation();
        let focus = cx.focus_handle();

        // Finding 14: load icons asynchronously on the background executor, never on the UI thread.
        let icon_px = (20.0 * scale).round().max(16.0) as u32;
        let icon_jobs: Vec<(String, Vec<rf_win::dock::model::IconSource>)> = all_windows
            .iter()
            .filter(|e| e.preview_accent.is_none())
            .map(|e| (e.item.icon_key(icon_px), e.item.icon_chain()))
            .collect();
        let icons = HashMap::new();
        if !icon_jobs.is_empty() {
            cx.spawn(async move |this, cx| {
                let loaded = cx
                    .background_executor()
                    .spawn(async move {
                        let mut out = HashMap::new();
                        for (key, chain) in icon_jobs {
                            if !out.contains_key(&key)
                                && let Ok(bgra) = icon_bgra_chain(&chain, icon_px)
                                && let Some(img) = to_render_image(bgra)
                            {
                                out.insert(key, img);
                            }
                        }
                        out
                    })
                    .await;
                let _ = this.update(cx, |v, cx| {
                    v.icons.extend(loaded);
                    cx.notify();
                });
            })
            .detach();
        }

        // M2: refresh Task View whenever the worker publishes a finished virtual-desktop change.
        if !preview_only {
            let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
            vdesk::subscribe_while(move || tx.unbounded_send(()).is_ok());
            cx.spawn(async move |this, cx| {
                use futures::StreamExt as _;
                while rx.next().await.is_some() {
                    let ok = this
                        .update(cx, |v, cx| {
                            v.sync_from_vdesk(cx);
                        })
                        .is_ok();
                    if !ok {
                        break;
                    }
                }
            })
            .detach();
        }

        TaskView {
            hwnd,
            wid: window_id,
            monitor_rect,
            work_rect,
            scale,
            primary,
            dark,
            animations,
            previous_fg,
            blurred_wall,
            all_windows,
            shown_windows,
            desktops: snap.desktops,
            current_desktop: snap.current,
            preview_desktop: None,
            window_desktops,
            hidden_hwnds,
            mru,
            kept_pictures,
            layout,
            thumbs: None,
            pictures: Vec::new(),
            desk_thumbs: None,
            icons,
            focus_row: FocusRow::Windows,
            focus_win: 0,
            focus_desk,
            hovered_win: None,
            hovered_desk: None,
            renaming: None,
            drag: None,
            drop_desk: None,
            opened_at: Instant::now(),
            closing_at: None,
            closing_reason: None,
            closing_from: 1.0,
            last_thumb_rects: Vec::new(),
            _motion: None,
            preview_only,
            focus,
        }
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    pub fn set_blurred_wallpaper(&mut self, img: Option<Arc<RenderImage>>, cx: &mut Context<Self>) {
        self.blurred_wall = img;
        cx.notify();
    }

    pub fn on_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.register_thumbs();
        if self.animations {
            self.run_motion(false, cx);
        }
        cx.notify();
    }

    fn active_desk_id(&self) -> u64 {
        self.preview_desktop.unwrap_or(self.current_desktop)
    }

    fn motion_progress(&self) -> f32 {
        if let Some(t) = self.closing_at {
            // Reversing mid-open starts from the exact progress reached instead of jumping to 1.0.
            let p = 1.0 - layout::ease_progress(t.elapsed().as_secs_f32() * 1000.0, self.animations);
            self.closing_from * p
        } else {
            layout::ease_progress(self.opened_at.elapsed().as_secs_f32() * 1000.0, self.animations)
        }
    }

    fn local_real_rect(&self, entry: &CardEntry) -> Rect {
        let r = entry.real_rect;
        Rect::new(
            r.left - self.monitor_rect.left,
            r.top - self.monitor_rect.top,
            r.right - self.monitor_rect.left,
            r.bottom - self.monitor_rect.top,
        )
    }

    fn register_thumbs(&mut self) {
        self.thumbs = None;
        self.desk_thumbs = None;
        if self.hwnd == 0 || self.preview_only {
            return;
        }
        let progress = self.motion_progress();
        let mut set = ThumbSet::new(Dwm, self.hwnd);
        let cards: Vec<(isize, bool, Rect)> = self
            .layout
            .cards
            .iter()
            .filter_map(|c| {
                let e = self.shown_windows.get(c.index)?;
                let boxr = if progress < 0.999 {
                    layout::lerp_rect(self.local_real_rect(e), c.thumb, progress)
                } else {
                    c.thumb
                };
                // Never register a DWM thumbnail for a window hidden by virtual desktops (index stays aligned via 0 -> None).
                let src = if self.hidden_hwnds.contains(&e.item.hwnd) { 0 } else { e.item.hwnd };
                Some((src, e.item.minimized, boxr))
            })
            .collect();
        self.pictures = set.show(&cards);
        self.thumbs = Some(set);

        if self.primary {
            let mut dset = ThumbSet::new(Dwm, self.hwnd);
            let mut dcards = Vec::new();
            for slot in &self.layout.desktops {
                let Some(idx) = slot.desktop_index else { continue };
                let Some(desk) = self.desktops.get(idx) else { continue };
                for (e, boxr) in desktop_window_rects(desk, &self.all_windows, &self.window_desktops, &self.mru, self.monitor_rect, slot.thumb) {
                    if !self.hidden_hwnds.contains(&e.item.hwnd) {
                        dcards.push((e.item.hwnd, e.item.minimized, boxr));
                    }
                }
            }
            let _ = dset.show(&dcards);
            self.desk_thumbs = Some(dset);
        }
    }

    fn update_motion_thumbs(&mut self) {
        let progress = self.motion_progress();
        let moves: Vec<(usize, Rect)> = self
            .layout
            .cards
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let e = self.shown_windows.get(c.index)?;
                let boxr = layout::lerp_rect(self.local_real_rect(e), c.thumb, progress);
                Some((i, boxr))
            })
            .collect();
        if let Some(thumbs) = &mut self.thumbs {
            if self.last_thumb_rects.len() < moves.len() {
                self.last_thumb_rects.resize(moves.len(), Rect::default());
            }
            for (i, boxr) in moves {
                if self.last_thumb_rects.get(i) != Some(&boxr) {
                    self.last_thumb_rects[i] = boxr;
                    thumbs.move_in(i, boxr);
                }
            }
        }
    }

    fn run_motion(&mut self, closing: bool, cx: &mut Context<Self>) {
        if !self.animations {
            self._motion = None;
            if closing {
                self.finish_close(cx);
            }
            return;
        }
        let reason = self.closing_reason;
        let weak = cx.entity().downgrade();
        let dur_ms = layout::MOTION_MS;
        let label = if closing { "task_view_close" } else { "task_view_open" };
        self._motion = Some(crate::shell::motion::run_on_vsync(label, cx, move |elapsed, cx| {
            let done = elapsed.as_secs_f32() * 1000.0 >= dur_ms;
            let keep = weak.update(cx, |v, cx| {
                v.update_motion_thumbs();
                cx.notify();
                if done {
                    v._motion = None;
                    if closing {
                        v.closing_reason = reason;
                        v.finish_close(cx);
                    }
                    false
                } else {
                    true
                }
            });
            matches!(keep, Ok(true))
        }));
    }

    fn relayout(&mut self, cx: &mut Context<Self>) {
        let desk = self.active_desk_id();
        self.shown_windows = filter_for_desktop(&self.all_windows, &self.window_desktops, desk);
        let sizes: Vec<Option<(i32, i32)>> = self.shown_windows.iter().map(|e| e.source_size).collect();
        self.layout = layout::plan(self.monitor_rect.width(), self.monitor_rect.height(), self.scale, &sizes, self.desktops.len(), self.primary);
        if self.focus_win >= self.shown_windows.len() {
            self.focus_win = self.shown_windows.len().saturating_sub(1);
        }
        if self.focus_desk > self.desktops.len() {
            self.focus_desk = self.desktops.len();
        }
        self.register_thumbs();
        cx.notify();
    }

    /// The window a card stands for, as it was when Task View opened.
    fn card_ref(&self, hwnd: isize) -> Option<WinRef> {
        self.all_windows.iter().find(|e| e.item.hwnd == hwnd).map(|e| WinRef { hwnd, pid: e.item.pid })
    }

    fn sync_from_vdesk(&mut self, cx: &mut Context<Self>) {
        if self.preview_only {
            self.relayout(cx);
            return;
        }
        // (a window that is gone, or whose handle another program's window has now, has no card any more)
        self.all_windows.retain(|e| same_window(WinRef { hwnd: e.item.hwnd, pid: e.item.pid }));
        let snap = vdesk::snapshot();
        self.desktops = snap.desktops;
        self.current_desktop = snap.current;
        self.window_desktops = snap.window_desktops.into_iter().collect();
        self.hidden_hwnds = snap.hidden.into_iter().collect();
        self.mru = snap.mru.into_iter().collect();
        self.kept_pictures = load_kept_pictures(&self.kept_pictures);
        self.relayout(cx);
    }

    pub fn request_close(&mut self, reason: CloseReason, cx: &mut Context<Self>) {
        if self.closing_at.is_some() {
            return;
        }
        self.closing_from = self.motion_progress();
        self.closing_reason = Some(reason);
        self.closing_at = Some(Instant::now());
        if self.animations {
            self.run_motion(true, cx);
        } else {
            self.finish_close(cx);
        }
    }

    /// Finding 3: NEVER call `close_all_windows(cx)` synchronously inside `this.update` (it would
    /// re-borrow the entity inside GPUI and panic!). Always defer like `shell/switcher/view.rs:512`.
    fn finish_close(&mut self, cx: &mut Context<Self>) {
        self.thumbs = None;
        self.desk_thumbs = None;
        let reason = self.closing_reason.take().unwrap_or(CloseReason::CancelRestorePrevious);
        let prev = self.previous_fg;
        let preview_only = self.preview_only;
        cx.defer(move |cx| {
            super::close_all_windows(cx);
            match reason {
                CloseReason::ActivateWindow(w) => {
                    if !preview_only {
                        // M3: single ordered worker command (switch, show, then activate popup/window).
                        vdesk::switch_and_activate(w.hwnd, Some(w.pid));
                    }
                }
                CloseReason::CancelRestorePrevious => {
                    // Finding 11: restore previous foreground ONLY on Escape / cancel.
                    if should_restore_previous_fg(reason) && prev != 0 && !preview_only {
                        std::thread::spawn(move || {
                            let mut ops = rf_win::switcher::activate::Win32Ops;
                            let _ = rf_win::switcher::activate::activate(&mut ops, prev);
                        });
                    }
                }
                CloseReason::SwitchDesktop => {
                    // vdesk::switch_to activates the target desktop's own remembered front window.
                }
            }
        });
    }

    fn post_close_and_watch(&mut self, hwnd: isize, pid: u32, cx: &mut Context<Self>) {
        if self.preview_only {
            self.all_windows.retain(|e| e.item.hwnd != hwnd);
            self.window_desktops.remove(&hwnd);
            self.relayout(cx);
            return;
        }
        // M9: post SC_CLOSE and only remove the card once the window is really gone.
        // If it stays alive (e.g. a cancelled "Save?" dialog), keep the card and bring a prompt on
        // another desktop forward.
        if !close_window_any_desktop(WinRef { hwnd, pid }) {
            return;
        }
        let was_other = self.window_desktops.get(&hwnd).copied().flatten().is_some_and(|d| d != self.current_desktop);
        cx.spawn(async move |this, cx| {
            for delay_ms in [150u64, 250, 500] {
                cx.background_executor().timer(Duration::from_millis(delay_ms)).await;
                // (a program that closes to the tray hides its window instead; on another desktop that cannot be told)
                let exists = same_window(WinRef { hwnd, pid }) && (was_other || vdesk::is_shown(hwnd));
                if should_remove_card_after_close(exists) {
                    let _ = this.update(cx, |v, cx| {
                        v.all_windows.retain(|e| e.item.hwnd != hwnd);
                        v.window_desktops.remove(&hwnd);
                        v.relayout(cx);
                    });
                    return;
                }
            }
            if was_other && vdesk::has_prompt(hwnd) {
                vdesk::switch_and_activate(hwnd, Some(pid));
            }
        })
        .detach();
    }

    fn close_card_window(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.shown_windows.get(idx).cloned() else { return };
        self.post_close_and_watch(entry.item.hwnd, entry.item.pid, cx);
    }

    fn activate_desktop_slot(&mut self, slot_idx: usize, cx: &mut Context<Self>) {
        let Some(slot) = self.layout.desktops.get(slot_idx) else { return };
        match slot.desktop_index {
            None => {
                // "New desktop"
                if self.preview_only {
                    let next_id = self.desktops.iter().map(|d| d.id).max().unwrap_or(0) + 1;
                    self.desktops.push(Desktop { id: next_id, name: format!("Desktop {next_id}") });
                    self.relayout(cx);
                } else {
                    vdesk::new_desktop(None);
                    self.sync_from_vdesk(cx);
                }
            }
            Some(i) => {
                let Some(id) = self.desktops.get(i).map(|d| d.id) else { return };
                if !self.preview_only {
                    vdesk::switch_to(id);
                }
                self.current_desktop = id;
                self.preview_desktop = None;
                // Finding 11: NEVER give focus back to the previous desktop's window!
                self.request_close(CloseReason::SwitchDesktop, cx);
            }
        }
    }

    fn close_desktop_id(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.desktops.len() <= 1 {
            return;
        }
        if self.preview_only {
            if let Some(pos) = self.desktops.iter().position(|d| d.id == id) {
                let neighbor = if pos > 0 { self.desktops[pos - 1].id } else { self.desktops[pos + 1].id };
                for v in self.window_desktops.values_mut() {
                    if *v == Some(id) {
                        *v = Some(neighbor);
                    }
                }
                self.desktops.remove(pos);
                if self.current_desktop == id {
                    self.current_desktop = neighbor;
                }
                self.relayout(cx);
            }
        } else {
            let _ = vdesk::close_desktop(id);
            self.sync_from_vdesk(cx);
        }
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some((id, name)) = self.renaming.take() else { return };
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            if self.preview_only {
                if let Some(d) = self.desktops.iter_mut().find(|d| d.id == id) {
                    d.name = trimmed.to_string();
                }
            } else {
                let _ = vdesk::rename_desktop(id, trimmed);
            }
        }
        self.sync_from_vdesk(cx);
    }

    fn move_window_to_desktop(&mut self, hwnd: isize, target: Option<u64>, cx: &mut Context<Self>) {
        if self.preview_only {
            self.window_desktops.insert(hwnd, target);
            self.relayout(cx);
        } else {
            vdesk::move_window(hwnd, self.card_ref(hwnd).map(|w| w.pid), target);
            self.sync_from_vdesk(cx);
        }
    }

    fn reorder_desktop_to(&mut self, id: u64, to_index: usize, cx: &mut Context<Self>) {
        if self.preview_only {
            if let Some(from) = self.desktops.iter().position(|d| d.id == id) {
                let to = to_index.min(self.desktops.len().saturating_sub(1));
                let d = self.desktops.remove(from);
                self.desktops.insert(to, d);
            }
            self.relayout(cx);
        } else {
            let _ = vdesk::reorder_desktop(id, to_index);
            self.sync_from_vdesk(cx);
        }
    }

    fn open_window_menu(&mut self, idx: usize, pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.shown_windows.get(idx).cloned() else { return };
        let hwnd = entry.item.hwnd;
        let pid = entry.item.pid;
        let seen = WinRef { hwnd, pid };
        let work = self.work_rect;
        let on_all = self.window_desktops.get(&hwnd) == Some(&None);
        let desks = self.desktops.clone();
        let preview_only = self.preview_only;
        let entity = cx.entity().clone();

        let mut items: Vec<Item> = Vec::new();
        // Snap left / Snap right
        items.push(Item::action(t!("Sola yasla"), MenuIcon::Lucide(L::PanelLeft), move |_, cx| {
            if !preview_only && same_window(seen) {
                super::snap_window(hwnd, work, true);
            }
            let _ = entity.update(cx, |v, cx| v.request_close(CloseReason::ActivateWindow(seen), cx));
        }));
        let entity2 = cx.entity().clone();
        items.push(Item::action(t!("Sağa yasla"), MenuIcon::Lucide(L::PanelRight), move |_, cx| {
            if !preview_only && same_window(seen) {
                super::snap_window(hwnd, work, false);
            }
            let _ = entity2.update(cx, |v, cx| v.request_close(CloseReason::ActivateWindow(seen), cx));
        }));
        items.push(Item::Separator);

        // Move to -> each desktop + New desktop
        for d in desks {
            let did = d.id;
            let ent = cx.entity().clone();
            let label = format!("{} {}", t!("Taşı:"), d.name);
            items.push(Item::action(label, MenuIcon::Lucide(L::Monitor), move |_, cx| {
                let _ = ent.update(cx, |v, cx| v.move_window_to_desktop(hwnd, Some(did), cx));
            }));
        }
        let ent_new = cx.entity().clone();
        items.push(Item::action(t!("Yeni masaüstüne taşı"), MenuIcon::Lucide(L::Plus), move |_, cx| {
            let _ = ent_new.update(cx, |v, cx| {
                let nid = v.desktops.iter().map(|d| d.id).max().unwrap_or(0) + 1;
                if v.preview_only {
                    v.desktops.push(Desktop { id: nid, name: format!("Desktop {nid}") });
                    v.move_window_to_desktop(hwnd, Some(nid), cx);
                } else {
                    vdesk::new_desktop_and_move_window(hwnd, Some(pid));
                    v.sync_from_vdesk(cx);
                }
            });
        }));
        items.push(Item::Separator);

        // Show this window on all desktops
        let ent_pin = cx.entity().clone();
        let pin_label = if on_all {
            t!("Yalnızca bu masaüstünde göster")
        } else {
            t!("Bu pencereyi tüm masaüstlerinde göster")
        };
        items.push(Item::action(pin_label, MenuIcon::Lucide(L::Pin), move |_, cx| {
            let _ = ent_pin.update(cx, |v, cx| {
                let target = if on_all { Some(v.current_desktop) } else { None };
                v.move_window_to_desktop(hwnd, target, cx);
            });
        }));
        items.push(Item::Separator);

        let ent_close = cx.entity().clone();
        items.push(Item::action(t!("Kapat"), MenuIcon::Lucide(L::X), move |_, cx| {
            let _ = ent_close.update(cx, |v, cx| v.post_close_and_watch(hwnd, pid, cx));
        }));

        fluent_menu::show_on_glass(Menu { quick: Vec::new(), items }, pos, window, cx);
    }

    fn key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let shift = ev.keystroke.modifiers.shift;

        // Inline desktop rename mode.
        if let Some((_, ref mut buf)) = self.renaming {
            match key {
                "escape" => {
                    self.renaming = None;
                    cx.notify();
                }
                "enter" => self.commit_rename(cx),
                "backspace" => {
                    buf.pop();
                    cx.notify();
                }
                _ => {
                    if let Some(ch) = ev.keystroke.key_char.as_deref() {
                        if !ch.is_empty() && ch.chars().all(|c| !c.is_control()) {
                            buf.push_str(ch);
                            cx.notify();
                        }
                    }
                }
            }
            return;
        }

        match key {
            "escape" => self.request_close(CloseReason::CancelRestorePrevious, cx),
            "tab" => {
                if self.primary {
                    self.focus_row = match self.focus_row {
                        FocusRow::Windows => FocusRow::Desktops,
                        FocusRow::Desktops => FocusRow::Windows,
                    };
                    if let FocusRow::Desktops = self.focus_row {
                        if shift {
                            self.focus_desk = self.layout.desktops.len().saturating_sub(1);
                        }
                    }
                    cx.notify();
                }
            }
            "left" | "right" | "up" | "down" => match self.focus_row {
                FocusRow::Windows => {
                    if !self.shown_windows.is_empty() {
                        let (dx, dy) = match key {
                            "left" => (-1, 0),
                            "right" => (1, 0),
                            "up" => (0, -1),
                            _ => (0, 1),
                        };
                        self.focus_win = layout::move_in_rows(&self.layout.rows, self.focus_win, dx, dy);
                        cx.notify();
                    }
                }
                FocusRow::Desktops => {
                    let max = self.layout.desktops.len().saturating_sub(1);
                    if key == "left" {
                        self.focus_desk = self.focus_desk.saturating_sub(1);
                    } else if key == "right" {
                        self.focus_desk = (self.focus_desk + 1).min(max);
                    }
                    cx.notify();
                }
            },
            "enter" => match self.focus_row {
                FocusRow::Windows => {
                    if let Some(e) = self.shown_windows.get(self.focus_win) {
                        self.request_close(CloseReason::ActivateWindow(WinRef { hwnd: e.item.hwnd, pid: e.item.pid }), cx);
                    }
                }
                FocusRow::Desktops => self.activate_desktop_slot(self.focus_desk, cx),
            },
            "delete" => match self.focus_row {
                FocusRow::Windows => self.close_card_window(self.focus_win, cx),
                FocusRow::Desktops => {
                    if let Some(slot) = self.layout.desktops.get(self.focus_desk)
                        && let Some(i) = slot.desktop_index
                        && let Some(d) = self.desktops.get(i)
                    {
                        self.close_desktop_id(d.id, cx);
                    }
                }
            },
            _ => {}
        }
    }
}

impl Render for TaskView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scale = self.scale;
        let lg = move |v: i32| px(v as f32 / scale);
        let scrim = if self.dark { rgba(0x0B0E14A8) } else { rgba(0xE8EEF6A6) };
        let card_bg = if self.dark { rgba(0x202020B8) } else { rgba(0xFFFFFFCC) };
        let header_fg = if self.dark { rgb(0xF3F3F3) } else { rgb(0x1B1B1B) };
        let muted_fg = if self.dark { rgba(0xFFFFFFAA) } else { rgba(0x1B1B1BAA) };
        let border_idle = if self.dark { rgba(0xFFFFFF22) } else { rgba(0x00000018) };
        // Neutral active edge (text colour at 50 %) — no blue accent outlines.
        let active_edge = if self.dark { rgba(0xF3F3F380) } else { rgba(0x1B1B1B80) };
        let strip_bg = if self.dark { rgba(0x16161ACC) } else { rgba(0xF3F5F8D8) };
        let progress = self.motion_progress();
        let icon_px = (20.0 * scale).round().max(16.0) as u32;

        let mut root = div()
            .id("task-view")
            .role(Role::Group)
            .aria_label(t!("Görev Görünümü"))
            .relative()
            .size_full()
            // Opaque theme-matched base so a missing blurred wallpaper on frame 1 never composites scrim over GPUI's white clear colour.
            .bg(if self.dark { rgb(0x0B0E14) } else { rgb(0xE8EEF6) })
            .track_focus(&self.focus)
            .key_context("TaskView")
            .font_family("Segoe UI Variable Text")
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| this.key_down(ev, cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                if this.renaming.is_some() {
                    this.commit_rename(cx);
                } else {
                    this.request_close(CloseReason::CancelRestorePrevious, cx);
                }
            }));

        // Blurred wallpaper backdrop + tinted scrim.
        if let Some(wall) = self.blurred_wall.clone() {
            root = root.child(gpui::img(wall).absolute().top_0().left_0().size_full().object_fit(ObjectFit::Cover));
        }
        root = root.child(div().absolute().top_0().left_0().size_full().bg(scrim));

        // Window preview cards.
        if self.shown_windows.is_empty() {
            let empty_msg = t!("Bu masaüstünde açık pencere yok");
            root = root.child(
                div()
                    .absolute()
                    .top(lg(0))
                    .left(lg(0))
                    .w(lg(self.layout.width))
                    .h(lg(self.layout.strip_rect.map(|r| r.top).unwrap_or(self.layout.height)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(15.0))
                    .text_color(muted_fg)
                    .child(empty_msg),
            );
        }

        for c in self.layout.cards.clone() {
            let Some(entry) = self.shown_windows.get(c.index).cloned() else { continue };
            let hwnd = entry.item.hwnd;
            let live = matches!(self.pictures.get(c.index), Some(Picture::Live(_)));
            let icon = self.icons.get(&entry.item.icon_key(icon_px)).cloned();
            let is_focused = self.focus_row == FocusRow::Windows && self.focus_win == c.index;
            let is_hovered = self.hovered_win == Some(c.index);
            let card_rect = if progress < 0.999 {
                layout::lerp_rect(self.local_real_rect(&entry), c.card, progress)
            } else {
                c.card
            };
            let header_h = c.header.height();
            let card_border = if is_focused || is_hovered { active_edge } else { border_idle };
            let win_label = if entry.item.title.trim().is_empty() { t!("(adsız)").to_string() } else { entry.item.title.clone() };
            let win_close_label = format!("{}: {win_label}", t!("Kapat"));

            root = root.child(
                div()
                    .id(("tv-win", c.index))
                    .role(Role::Button)
                    .aria_label(win_label.clone())
                    .absolute()
                    .left(lg(card_rect.left))
                    .top(lg(card_rect.top))
                    .w(lg(card_rect.width()))
                    .h(lg(card_rect.height()))
                    .rounded(px(8.0))
                    .bg(card_bg)
                    .border_2()
                    .border_color(card_border)
                    .overflow_hidden()
                    .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                        if *over {
                            this.hovered_win = Some(c.index);
                        } else if this.hovered_win == Some(c.index) {
                            this.hovered_win = None;
                        }
                        cx.notify();
                    }))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.drag = Some(DragState::Window { hwnd });
                        let _ = ev;
                    }))
                    .on_mouse_up(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if matches!(this.drag, Some(DragState::Window { hwnd: d }) if d == hwnd) {
                            this.drag = None;
                            if let Some(w) = this.card_ref(hwnd) {
                                this.request_close(CloseReason::ActivateWindow(w), cx);
                            }
                        }
                    }))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_window_menu(c.index, ev.position, window, cx);
                    }))
                    .child(
                        div()
                            .h(lg(header_h))
                            .px(px(8.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when_some(icon.clone(), |d, img| d.child(gpui::img(img).size(px(16.0)).rounded(px(3.0))))
                            .child(div().flex_1().truncate().text_size(px(12.0)).text_color(header_fg).child(entry.item.title.clone()))
                            .when(is_hovered || is_focused, |d| {
                                d.child(
                                    div()
                                        .id(("tv-win-close", c.index))
                                        .role(Role::Button)
                                        .aria_label(win_close_label.clone())
                                        .size(px(20.0))
                                        .rounded(px(4.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_color(header_fg)
                                        .hover(|s| s.bg(rgb(0xC42B1C)).text_color(rgb(0xFFFFFF)))
                                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.close_card_window(c.index, cx);
                                        }))
                                        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                        .child(rf_ui::Icon::new(L::X).size(px(12.0))),
                                )
                            }),
                    )
                    .child({
                        let body = div()
                            .w_full()
                            .h(lg((card_rect.height() - header_h).max(0)))
                            .bg(if self.dark { rgba(0x11111590) } else { rgba(0x00000010) })
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap(px(8.0));
                        if let Some(img) = entry.preview_picture.clone() {
                            body.child(gpui::img(img).size_full().object_fit(ObjectFit::Contain))
                        } else if self.hidden_hwnds.contains(&hwnd) {
                            if let Some((_, img)) = self.kept_pictures.get(&hwnd).cloned() {
                                body.child(gpui::img(img).size_full().object_fit(ObjectFit::Contain))
                            } else {
                                body.when_some(icon.clone(), |d, img| d.child(gpui::img(img).size(px(48.0))))
                            }
                        } else if let Some((tint, subtitle)) = entry.preview_accent {
                            body.bg(rgb(tint))
                                .child(
                                    div()
                                        .px(px(12.0))
                                        .py(px(6.0))
                                        .rounded(px(6.0))
                                        .bg(rgba(0x00000044))
                                        .text_color(rgb(0xFFFFFF))
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(subtitle),
                                )
                        } else {
                            body.when(!live, |d| d.when_some(icon.clone(), |d, img| d.child(gpui::img(img).size(px(48.0)))))
                        }
                    }),
            );
        }

        // Bottom desktop strip (primary monitor only).
        if let Some(strip) = self.layout.strip_rect {
            root = root.child(
                div()
                    .absolute()
                    .left(lg(strip.left))
                    .top(lg(strip.top))
                    .w(lg(strip.width()))
                    .h(lg(strip.height()))
                    .bg(strip_bg)
                    .border_t_1()
                    .border_color(border_idle),
            );

            for (slot_idx, slot) in self.layout.desktops.clone().into_iter().enumerate() {
                let is_focused = self.focus_row == FocusRow::Desktops && self.focus_desk == slot_idx;
                let is_hovered = self.hovered_desk == Some(slot_idx);
                let is_drop = self.drop_desk == Some(slot_idx);

                match slot.desktop_index {
                    Some(di) => {
                        let Some(desk) = self.desktops.get(di).cloned() else { continue };
                        let is_current = desk.id == self.current_desktop;
                        let is_renaming = self.renaming.as_ref().map(|(id, _)| *id) == Some(desk.id);
                        let label_text = match &self.renaming {
                            Some((id, buf)) if *id == desk.id => format!("{buf}|"),
                            _ => desk.name.clone(),
                        };
                        let border = if is_drop || is_focused || is_current { active_edge } else { border_idle };
                        let can_close = self.desktops.len() > 1 && (is_hovered || is_focused);
                        let did = desk.id;
                        let desk_label = desk.name.clone();
                        let desk_rename_label = format!("{}: {}", t!("Yeniden adlandır"), desk.name);
                        let desk_close_label = format!("{}: {}", t!("Kapat"), desk.name);

                        root = root.child(
                            div()
                                .id(("tv-desk", slot_idx))
                                .role(Role::Button)
                                .aria_label(desk_label)
                                .absolute()
                                .left(lg(slot.card.left))
                                .top(lg(slot.card.top))
                                .w(lg(slot.card.width()))
                                .h(lg(slot.card.height()))
                                .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                                    if *over {
                                        this.hovered_desk = Some(slot_idx);
                                        if this.drag.is_some() {
                                            this.drop_desk = Some(slot_idx);
                                        } else {
                                            this.preview_desktop = Some(did);
                                            this.relayout(cx);
                                            return;
                                        }
                                    } else {
                                        if this.hovered_desk == Some(slot_idx) {
                                            this.hovered_desk = None;
                                        }
                                        if this.drop_desk == Some(slot_idx) {
                                            this.drop_desk = None;
                                        }
                                        if this.preview_desktop == Some(did) && this.drag.is_none() {
                                            this.preview_desktop = None;
                                            this.relayout(cx);
                                            return;
                                        }
                                    }
                                    cx.notify();
                                }))
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.drag = Some(DragState::Desktop { id: did });
                                }))
                                .on_mouse_up(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    let drag = this.drag.take();
                                    this.drop_desk = None;
                                    match drag {
                                        Some(DragState::Window { hwnd }) => {
                                            this.move_window_to_desktop(hwnd, Some(did), cx);
                                        }
                                        Some(DragState::Desktop { id }) if id != did => {
                                            this.reorder_desktop_to(id, di, cx);
                                        }
                                        _ => {
                                            this.activate_desktop_slot(slot_idx, cx);
                                        }
                                    }
                                }))
                                .child(
                                    div()
                                        .h(lg(slot.label.height()))
                                        .px(px(4.0))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .id(("tv-desk-name", slot_idx))
                                                .role(Role::Button)
                                                .aria_label(desk_rename_label)
                                                .flex_1()
                                                .truncate()
                                                .text_size(px(12.0))
                                                .font_weight(if is_current { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                                .text_color(if is_renaming { active_edge } else { header_fg })
                                                .on_mouse_down(MouseButton::Left, {
                                                    let rename_name = desk.name.clone();
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.renaming = Some((did, rename_name.clone()));
                                                        cx.notify();
                                                    })
                                                })
                                                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                .child(label_text),
                                        )
                                        .when(can_close, |d| {
                                            d.child(
                                                div()
                                                    .id(("tv-desk-close", slot_idx))
                                                    .role(Role::Button)
                                                    .aria_label(desk_close_label)
                                                    .size(px(18.0))
                                                    .rounded(px(4.0))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_color(header_fg)
                                                    .hover(|s| s.bg(rgb(0xC42B1C)).text_color(rgb(0xFFFFFF)))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.close_desktop_id(did, cx);
                                                    }))
                                                    .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                    .child(rf_ui::Icon::new(L::X).size(px(12.0))),
                                            )
                                        }),
                                )
                                .child({
                                    let thumb_box = div()
                                        .relative()
                                        .w_full()
                                        .h(lg(slot.thumb.height()))
                                        .rounded(px(6.0))
                                        .bg(card_bg)
                                        .border_2()
                                        .border_color(border)
                                        .overflow_hidden();
                                    {
                                        let mut tb = thumb_box;
                                        let items = desktop_window_rects(&desk, &self.all_windows, &self.window_desktops, &self.mru, self.monitor_rect, slot.thumb);
                                        for (e, boxr) in items {
                                            let rel_l = (boxr.left - slot.thumb.left).max(0);
                                            let rel_t = (boxr.top - slot.thumb.top).max(0);
                                            let rel_w = boxr.width().max(8);
                                            let rel_h = boxr.height().max(8);
                                            if let Some(img) = e.preview_picture.clone().or_else(|| {
                                                self.hidden_hwnds.contains(&e.item.hwnd).then(|| self.kept_pictures.get(&e.item.hwnd).map(|(_, img)| img.clone())).flatten()
                                            }) {
                                                tb = tb.child(
                                                    div()
                                                        .absolute()
                                                        .left(lg(rel_l))
                                                        .top(lg(rel_t))
                                                        .w(lg(rel_w))
                                                        .h(lg(rel_h))
                                                        .rounded(px(2.0))
                                                        .overflow_hidden()
                                                        .border_1()
                                                        .border_color(rgba(0xFFFFFF30))
                                                        .child(gpui::img(img).size_full().object_fit(ObjectFit::Contain)),
                                                );
                                            } else if let Some((tint, _)) = e.preview_accent {
                                                tb = tb.child(
                                                    div()
                                                        .absolute()
                                                        .left(lg(rel_l))
                                                        .top(lg(rel_t))
                                                        .w(lg(rel_w))
                                                        .h(lg(rel_h))
                                                        .rounded(px(2.0))
                                                        .bg(rgb(tint))
                                                        .border_1()
                                                        .border_color(rgba(0xFFFFFF30)),
                                                );
                                            }
                                        }
                                        tb
                                    }
                                }),
                        );
                    }
                    None => {
                        // "New desktop" tile
                        let border = if is_focused || is_hovered { active_edge } else { border_idle };
                        root = root.child(
                            div()
                                .id("tv-new-desk")
                                .role(Role::Button)
                                .aria_label(t!("Yeni masaüstü"))
                                .absolute()
                                .left(lg(slot.card.left))
                                .top(lg(slot.card.top))
                                .w(lg(slot.card.width()))
                                .h(lg(slot.card.height()))
                                .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                                    if *over {
                                        this.hovered_desk = Some(slot_idx);
                                    } else if this.hovered_desk == Some(slot_idx) {
                                        this.hovered_desk = None;
                                    }
                                    cx.notify();
                                }))
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.activate_desktop_slot(slot_idx, cx);
                                }))
                                .child(
                                    div()
                                        .h(lg(slot.label.height()))
                                        .px(px(4.0))
                                        .flex()
                                        .items_center()
                                        .text_size(px(12.0))
                                        .text_color(header_fg)
                                        .child(t!("Yeni masaüstü")),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .h(lg(slot.thumb.height()))
                                        .rounded(px(6.0))
                                        .bg(card_bg)
                                        .border_2()
                                        .border_color(border)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_color(header_fg)
                                        .child(rf_ui::Icon::new(L::Plus).size(px(22.0))),
                                ),
                        );
                    }
                }
            }
        }

        root.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{CloseReason, should_remove_card_after_close, should_restore_previous_fg, strip_order_back_to_front};

    #[test]
    fn strip_takes_top_four_in_mru_order_and_draws_front_last() {
        let all = [1, 2, 3, 4, 5, 6];
        let mru = [5, 3, 1, 6, 2];
        // Top 4 MRU = [5, 3, 1, 6], reversed so front (5) is drawn last (on top).
        assert_eq!(strip_order_back_to_front(&all, Some(&mru)), vec![6, 1, 3, 5]);
        // Without MRU: first 4 reversed.
        assert_eq!(strip_order_back_to_front(&all, None), vec![4, 3, 2, 1]);
    }

    #[test]
    fn finding_11_only_cancel_restores_previous_foreground() {
        assert!(should_restore_previous_fg(CloseReason::CancelRestorePrevious));
        assert!(!should_restore_previous_fg(CloseReason::SwitchDesktop));
        assert!(!should_restore_previous_fg(CloseReason::ActivateWindow(rf_win::dock::winops::WinRef { hwnd: 42, pid: 1 })));
    }

    #[test]
    fn m9_cancelled_save_dialog_keeps_card() {
        assert!(!should_remove_card_after_close(true), "window stayed alive (e.g. Save? cancelled): keep card");
        assert!(should_remove_card_after_close(false), "window is gone: remove card");
    }
}
