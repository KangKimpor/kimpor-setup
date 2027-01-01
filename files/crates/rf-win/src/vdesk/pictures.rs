//! In-memory last pictures of windows taken just before hiding them on a desktop switch.
//!
//! Never writes anything (pixels, titles, paths) to disk or logs.
//! - Captured with `PrintWindow(hwnd, dc, PW_RENDERFULLCONTENT)` on a single helper thread.
//! - At most ONE stuck helper thread at a time: while a capture is stuck in a hung program,
//!   subsequent captures return immediately without spawning more threads.
//! - Shared budget of 80 ms per desktop switch (MRU first).
//! - Downscaled to at most 640 px on the longer side before storing; capped at 40 entries (oldest out first).
//! - BGRA pixel layout matches GPUI's `RenderImage` directly.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

/// Maximum stored width and height (px) to keep memory small: 40 pictures are 64 MB at most.
pub const MAX_SIDE: u32 = 640;
/// Windows with more pixels than an 8K screen are not captured at all (the full picture is in memory for a moment).
const MAX_SOURCE_PIXELS: i64 = 7680 * 4320;
/// Maximum number of kept pictures (oldest evicted first).
pub const MAX_KEPT: usize = 40;
/// Shared wall-clock budget for capturing windows during one desktop switch.
pub const CAPTURE_BUDGET: Duration = Duration::from_millis(80);

/// One downscaled BGRA picture of a window kept strictly in memory.
#[derive(Clone, Debug)]
pub struct KeptPicture {
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<[u8]>,
}

/// Outcome of a bounded picture capture attempt.
#[derive(Clone, Debug)]
pub enum CaptureOutcome {
    Picture(KeptPicture),
    /// Window could not be captured, or capture was skipped (e.g. another helper is stuck).
    None,
    /// Helper did not finish within the remaining budget (marked stuck until it returns).
    TimedOut,
}

/// LRU-bounded in-memory picture cache (max [`MAX_KEPT`], oldest out first).
#[derive(Default)]
pub struct PictureStore {
    entries: HashMap<isize, KeptPicture>,
    order: VecDeque<isize>,
}

impl PictureStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, hwnd: isize, pic: KeptPicture) {
        if self.entries.contains_key(&hwnd) {
            self.order.retain(|&h| h != hwnd);
        } else {
            while self.entries.len() >= MAX_KEPT {
                if let Some(oldest) = self.order.pop_front() {
                    self.entries.remove(&oldest);
                } else {
                    break;
                }
            }
        }
        self.order.push_back(hwnd);
        self.entries.insert(hwnd, pic);
    }

    pub fn get(&self, hwnd: isize) -> Option<&KeptPicture> {
        self.entries.get(&hwnd)
    }

    pub fn remove(&mut self, hwnd: isize) -> bool {
        self.order.retain(|&h| h != hwnd);
        self.entries.remove(&hwnd).is_some()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn snapshot(&self) -> HashMap<isize, KeptPicture> {
        self.entries.clone()
    }
}

/// Downscales BGRA image data so that neither side is longer than `max` (aspect ratio preserved).
pub fn shrink_bgra(src: &[u8], w: u32, h: u32, max: u32) -> (u32, u32, Vec<u8>) {
    if w == 0 || h == 0 || src.len() < (w as usize) * (h as usize) * 4 {
        return (0, 0, Vec::new());
    }
    let long = w.max(h);
    if long <= max || max == 0 {
        return (w, h, src[..(w as usize) * (h as usize) * 4].to_vec());
    }
    let nw = ((w as u64 * max as u64) / long as u64).max(1) as u32;
    let nh = ((h as u64 * max as u64) / long as u64).max(1) as u32;
    let mut out = vec![0u8; (nw as usize) * (nh as usize) * 4];
    for y in 0..nh {
        let sy = ((y as u64 * h as u64) / nh as u64).min((h - 1) as u64) as usize;
        for x in 0..nw {
            let sx = ((x as u64 * w as u64) / nw as u64).min((w - 1) as u64) as usize;
            let si = (sy * w as usize + sx) * 4;
            let di = (y as usize * nw as usize + x as usize) * 4;
            out[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
    (nw, nh, out)
}

/// The part of a `w` wide BGRA picture inside `cut` (left, top, right, bottom; within the picture), without its frame around it.
fn cropped(src: &[u8], w: usize, cut: (usize, usize, usize, usize)) -> Vec<u8> {
    let (l, t, r, b) = cut;
    let mut out = Vec::with_capacity((r - l) * (b - t) * 4);
    for y in t..b {
        out.extend_from_slice(&src[(y * w + l) * 4..(y * w + r) * 4]);
    }
    out
}

/// Helper flag ensuring at most one stuck `PrintWindow` thread exists at a time.
static HELPER_STUCK: AtomicBool = AtomicBool::new(false);

pub fn is_helper_stuck() -> bool {
    HELPER_STUCK.load(Ordering::Acquire)
}

/// Runs `capture_win32` on a helper thread with a strict timeout.
/// If a previous helper is still stuck, returns `CaptureOutcome::None` immediately without spawning.
pub fn capture_bounded(hwnd: isize, budget: Duration) -> CaptureOutcome {
    if budget.is_zero() || hwnd == 0 || HELPER_STUCK.load(Ordering::Acquire) {
        return CaptureOutcome::None;
    }
    // Optimistically claim the single slot before spawning.
    if HELPER_STUCK.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return CaptureOutcome::None;
    }
    let (tx, rx) = mpsc::channel::<Option<KeptPicture>>();
    let spawned = std::thread::Builder::new().name("rf-vdesk-cap".into()).spawn(move || {
        let pic = capture_win32(hwnd);
        // Clear the flag when we finish (if the caller already timed out, `tx.send` drops `pic`).
        HELPER_STUCK.store(false, Ordering::Release);
        let _ = tx.send(pic);
    });
    if spawned.is_err() {
        HELPER_STUCK.store(false, Ordering::Release);
        return CaptureOutcome::None;
    }
    match rx.recv_timeout(budget) {
        Ok(Some(pic)) => CaptureOutcome::Picture(pic),
        Ok(None) => CaptureOutcome::None,
        Err(mpsc::RecvTimeoutError::Timeout) => CaptureOutcome::TimedOut,
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            HELPER_STUCK.store(false, Ordering::Release);
            CaptureOutcome::None
        }
    }
}

/// Captures `hwnd` using `PrintWindow(hwnd, dc, PW_RENDERFULLCONTENT)` and shrinks to <= 640 px.
/// Never logs window titles, paths, or pixel contents.
fn capture_win32(hwnd: isize) -> Option<KeptPicture> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS,
        DeleteDC, DeleteObject, GetDIBits, GetWindowDC, ReleaseDC, SelectObject,
    };
    use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

    let h = HWND(hwnd as *mut _);
    let mut r = RECT::default();
    if unsafe { GetWindowRect(h, &mut r) }.is_err() {
        return None;
    }
    let w = r.right - r.left;
    let ht = r.bottom - r.top;
    if w <= 0 || ht <= 0 || i64::from(w) * i64::from(ht) > MAX_SOURCE_PIXELS {
        return None;
    }
    unsafe {
        let hdc = GetWindowDC(Some(h));
        if hdc.0.is_null() {
            return None;
        }
        let mem = CreateCompatibleDC(Some(hdc));
        if mem.0.is_null() {
            ReleaseDC(Some(h), hdc);
            return None;
        }
        let bmp = CreateCompatibleBitmap(hdc, w, ht);
        if bmp.0.is_null() {
            let _ = DeleteDC(mem);
            ReleaseDC(Some(h), hdc);
            return None;
        }
        let old = SelectObject(mem, bmp.into());
        let ok = PrintWindow(h, mem, PRINT_WINDOW_FLAGS(2)).as_bool(); // PW_RENDERFULLCONTENT
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -ht, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // (GetDIBits wants the bitmap in no device context)
        SelectObject(mem, old);
        let mut raw = vec![0u8; (w as usize) * (ht as usize) * 4];
        let lines = if ok {
            GetDIBits(mem, bmp, 0, ht as u32, Some(raw.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS)
        } else {
            0
        };
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(Some(h), hdc);
        if lines != ht {
            return None;
        }
        // Reject completely blank captures (e.g. a window that did not draw into PrintWindow).
        let mut has_content = false;
        for chunk in raw.chunks_exact_mut(4) {
            if chunk[0] != 0 || chunk[1] != 0 || chunk[2] != 0 {
                has_content = true;
            }
            chunk[3] = 255;
        }
        if !has_content {
            return None;
        }
        // (a window's rectangle has an invisible border to drag it by, which is black in the picture)
        let mut seen = RECT::default();
        let visible = DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, std::ptr::from_mut(&mut seen).cast(), size_of::<RECT>() as u32).is_ok();
        let (l, t) = ((seen.left - r.left).max(0), (seen.top - r.top).max(0));
        let (rt, b) = ((seen.right - r.left).min(w), (seen.bottom - r.top).min(ht));
        let (w, ht) = if visible && rt > l && b > t {
            raw = cropped(&raw, w as usize, (l as usize, t as usize, rt as usize, b as usize));
            (rt - l, b - t)
        } else {
            (w, ht)
        };
        let (sw, sh, bgra) = shrink_bgra(&raw, w as u32, ht as u32, MAX_SIDE);
        if sw == 0 || sh == 0 {
            return None;
        }
        Some(KeptPicture { width: sw, height: sh, bgra: Arc::from(bgra) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pic(w: u32, h: u32, v: u8) -> KeptPicture {
        KeptPicture { width: w, height: h, bgra: Arc::from(vec![v; (w * h * 4) as usize]) }
    }

    #[test]
    fn shrink_caps_both_sides_at_640_and_keeps_aspect() {
        let src = vec![99u8; 1280 * 720 * 4];
        let (w, h, out) = shrink_bgra(&src, 1280, 720, MAX_SIDE);
        assert_eq!((w, h), (640, 360));
        assert_eq!(out.len(), 640 * 360 * 4);

        let small = vec![11u8; 320 * 200 * 4];
        let (w2, h2, out2) = shrink_bgra(&small, 320, 200, MAX_SIDE);
        assert_eq!((w2, h2), (320, 200));
        assert_eq!(out2.len(), 320 * 200 * 4);

        // a narrow window as high as a portrait screen
        let (w3, h3, out3) = shrink_bgra(&vec![5u8; 640 * 2560 * 4], 640, 2560, MAX_SIDE);
        assert_eq!((w3, h3), (160, 640));
        assert_eq!(out3.len(), 160 * 640 * 4);
    }

    #[test]
    fn the_invisible_border_is_cut_off() {
        // 4 x 3, each pixel its own number; the border is one pixel left, right and below
        let src: Vec<u8> = (0..12u8).flat_map(|n| [n; 4]).collect();
        let want: Vec<u8> = [1u8, 2, 5, 6].into_iter().flat_map(|n| [n; 4]).collect();
        assert_eq!(cropped(&src, 4, (1, 0, 3, 2)), want);
    }

    #[test]
    fn store_caps_at_40_evicts_oldest_and_supports_remove_and_clear() {
        let mut s = PictureStore::new();
        for h in 1..=45 {
            s.insert(h, pic(4, 4, h as u8));
        }
        assert_eq!(s.len(), MAX_KEPT);
        for old in 1..=5 {
            assert!(s.get(old).is_none(), "oldest {old} should be evicted");
        }
        for kept in 6..=45 {
            assert!(s.get(kept).is_some(), "{kept} should stay");
        }
        // Refresh 6 -> inserting 46 must evict 7, not 6.
        s.insert(6, pic(4, 4, 200));
        s.insert(46, pic(4, 4, 201));
        assert!(s.get(6).is_some());
        assert!(s.get(7).is_none());

        assert!(s.remove(10));
        assert!(s.get(10).is_none());
        s.clear();
        assert!(s.is_empty());
    }
}
