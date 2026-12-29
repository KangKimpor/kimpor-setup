//! Background worker pool for Windows Shell icons, file thumbnails (`IShellItemImageFactory`),
//! WIC image previews, and UTF-8/UTF-16 text file previews.

use crate::model::to_long_path;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use windows::core::{Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetObjectW, SelectObject,
    BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapInterpolationModeFant, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SHGetFileInfoW,
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES,
    SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, DrawIconEx, PostMessageW, DI_NORMAL, HICON};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct IconKey {
    pub id: String,
    pub size: u32,
    pub thumbnail: bool,
}

pub struct IconRequest {
    pub key: IconKey,
    pub parsing_name: String,
    pub is_dir: bool,
    pub generation: u64,
}

pub struct IconResult {
    pub key: IconKey,
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA pixels ready for Direct2D `CreateBitmap`.
    pub bgra: Vec<u8>,
}

pub struct PreviewRequest {
    pub path: PathBuf,
    pub parsing_name: String,
    pub max_w: u32,
    pub max_h: u32,
    pub generation: u64,
}

pub enum PreviewContent {
    Image {
        width: u32,
        height: u32,
        orig_width: u32,
        orig_height: u32,
        bgra: Vec<u8>,
    },
    Text(String),
    Empty(String),
}

pub struct PreviewResult {
    pub generation: u64,
    pub content: PreviewContent,
}

struct SharedQueue {
    icon_jobs: VecDeque<IconRequest>,
    icon_results: Vec<IconResult>,
    preview_job: Option<PreviewRequest>,
    preview_result: Option<PreviewResult>,
    current_icon_gen: u64,
    shutdown: bool,
}

pub struct MediaWorker {
    state: Arc<(Mutex<SharedQueue>, Condvar)>,
}

impl MediaWorker {
    pub fn start(hwnd: HWND, msg_icon: u32, msg_preview: u32) -> Self {
        let state = Arc::new((
            Mutex::new(SharedQueue {
                icon_jobs: VecDeque::new(),
                icon_results: Vec::new(),
                preview_job: None,
                preview_result: None,
                current_icon_gen: 0,
                shutdown: false,
            }),
            Condvar::new(),
        ));

        let hwnd_raw = hwnd.0 as usize;

        // 2 icon/thumbnail workers + 1 preview worker.
        for worker_idx in 0..2 {
            let st = state.clone();
            let _ = thread::Builder::new()
                .name(format!("explorer-icon-{worker_idx}"))
                .spawn(move || {
                    unsafe {
                        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                    }
                    icon_worker_loop(st, hwnd_raw, msg_icon);
                    unsafe {
                        CoUninitialize();
                    }
                });
        }

        {
            let st = state.clone();
            let _ = thread::Builder::new()
                .name("explorer-preview".into())
                .spawn(move || {
                    unsafe {
                        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                    }
                    preview_worker_loop(st, hwnd_raw, msg_preview);
                    unsafe {
                        CoUninitialize();
                    }
                });
        }

        Self { state }
    }

    pub fn set_generation(&self, gen: u64) {
        let (lock, _) = &*self.state;
        let mut q = lock.lock().unwrap();
        q.current_icon_gen = gen;
        q.icon_jobs.retain(|r| r.generation == 0 || r.generation == gen);
    }

    #[cfg(test)]
    pub fn current_generation(&self) -> u64 {
        let (lock, _) = &*self.state;
        lock.lock().unwrap().current_icon_gen
    }

    pub fn request_icon(&self, req: IconRequest) -> Option<IconKey> {
        let (lock, cv) = &*self.state;
        let mut q = lock.lock().unwrap();
        let evicted = enqueue_icon_job(&mut q.icon_jobs, req, 256);
        cv.notify_one();
        evicted
    }

    pub fn drain_icon_results(&self) -> Vec<IconResult> {
        let (lock, _) = &*self.state;
        let mut q = lock.lock().unwrap();
        std::mem::take(&mut q.icon_results)
    }

    pub fn request_preview(&self, req: PreviewRequest) {
        let (lock, cv) = &*self.state;
        let mut q = lock.lock().unwrap();
        q.preview_job = Some(req);
        cv.notify_all();
    }

    pub fn take_preview_result(&self) -> Option<PreviewResult> {
        let (lock, _) = &*self.state;
        let mut q = lock.lock().unwrap();
        q.preview_result.take()
    }
}

/// Enqueues an icon request into a bounded queue, returning the evicted `IconKey` if an older
/// queued job had to be dropped so the UI can remove it from `requested_icons` and re-request it
/// when scrolled back into view.
pub fn enqueue_icon_job(
    queue: &mut VecDeque<IconRequest>,
    req: IconRequest,
    max_jobs: usize,
) -> Option<IconKey> {
    let evicted = if queue.len() >= max_jobs {
        queue.pop_front().map(|old| old.key)
    } else {
        None
    };
    queue.push_back(req);
    evicted
}

impl Drop for MediaWorker {
    fn drop(&mut self) {
        let (lock, cv) = &*self.state;
        let mut q = lock.lock().unwrap();
        q.shutdown = true;
        cv.notify_all();
    }
}

fn icon_worker_loop(state: Arc<(Mutex<SharedQueue>, Condvar)>, hwnd_raw: usize, msg_icon: u32) {
    let (lock, cv) = &*state;
    loop {
        let job = {
            let mut q = lock.lock().unwrap();
            while q.icon_jobs.is_empty() && !q.shutdown {
                q = cv.wait(q).unwrap();
            }
            if q.shutdown {
                return;
            }
            // Pop from back so most recently visible viewport icons load first.
            let job = q.icon_jobs.pop_back();
            let cur_gen = q.current_icon_gen;
            match job {
                Some(j) if j.generation == 0 || j.generation == cur_gen => j,
                _ => continue,
            }
        };

        if let Some((w, h, bgra)) = load_shell_icon(&job.parsing_name, job.key.size, job.key.thumbnail, job.is_dir) {
            let mut q = lock.lock().unwrap();
            let was_empty = q.icon_results.is_empty();
            q.icon_results.push(IconResult {
                key: job.key,
                width: w,
                height: h,
                bgra,
            });
            drop(q);
            if was_empty {
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), msg_icon, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
}

fn preview_worker_loop(state: Arc<(Mutex<SharedQueue>, Condvar)>, hwnd_raw: usize, msg_preview: u32) {
    let (lock, cv) = &*state;
    loop {
        let job = {
            let mut q = lock.lock().unwrap();
            while q.preview_job.is_none() && !q.shutdown {
                q = cv.wait(q).unwrap();
            }
            if q.shutdown {
                return;
            }
            q.preview_job.take().unwrap()
        };

        let content = load_preview(&job.path, &job.parsing_name, job.max_w, job.max_h);
        let mut q = lock.lock().unwrap();
        q.preview_result = Some(PreviewResult {
            generation: job.generation,
            content,
        });
        drop(q);
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), msg_preview, WPARAM(0), LPARAM(0));
        }
    }
}

/// Extracts a premultiplied BGRA thumbnail or icon for a shell item or path.
fn load_shell_icon(
    parsing_name: &str,
    size: u32,
    thumbnail: bool,
    is_dir: bool,
) -> Option<(u32, u32, Vec<u8>)> {
    let sz = size.clamp(16, 256) as i32;
    unsafe {
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(parsing_name), None) {
            if let Ok(factory) = item.cast::<IShellItemImageFactory>() {
                let flags = if thumbnail {
                    SIIGBF_RESIZETOFIT
                } else {
                    SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK
                };
                if let Ok(hbmp) = factory.GetImage(SIZE { cx: sz, cy: sz }, flags) {
                    let out = hbitmap_to_pbgra(hbmp);
                    let _ = DeleteObject(hbmp.into());
                    if out.is_some() {
                        return out;
                    }
                }
            }
        }
        // Fallback via SHGetFileInfoW (fast & works for extension-only or virtual items).
        let mut shfi = SHFILEINFOW::default();
        let mut flags = SHGFI_ICON | SHGFI_USEFILEATTRIBUTES;
        flags |= if sz <= 20 { SHGFI_SMALLICON } else { SHGFI_LARGEICON };
        let attrs = if is_dir { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
        let name = HSTRING::from(parsing_name);
        let ok = SHGetFileInfoW(
            PCWSTR(name.as_ptr()),
            attrs,
            Some(&mut shfi),
            size_of::<SHFILEINFOW>() as u32,
            flags,
        );
        if ok != 0 && !shfi.hIcon.is_invalid() {
            let out = hicon_to_pbgra(shfi.hIcon, sz);
            let _ = DestroyIcon(shfi.hIcon);
            return out;
        }
    }
    None
}

unsafe fn hbitmap_to_pbgra(hbmp: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let mut bmp = BITMAP::default();
    if GetObjectW(hbmp.into(), size_of::<BITMAP>() as i32, Some((&mut bmp as *mut BITMAP).cast())) == 0 {
        return None;
    }
    let w = bmp.bmWidth;
    let h = bmp.bmHeight.abs();
    if !(1..=512).contains(&w) || !(1..=512).contains(&h) {
        return None;
    }
    let mut bih = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h, // top-down
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let dib = CreateDIBSection(
        None,
        &BITMAPINFO { bmiHeader: bih, ..Default::default() },
        DIB_RGB_COLORS,
        &mut bits,
        None,
        0,
    )
    .ok()?;

    let dc_src = CreateCompatibleDC(None);
    let dc_dst = CreateCompatibleDC(None);
    let old_src = SelectObject(dc_src, hbmp.into());
    let old_dst = SelectObject(dc_dst, dib.into());
    let _ = windows::Win32::Graphics::Gdi::BitBlt(
        dc_dst,
        0,
        0,
        w,
        h,
        Some(dc_src),
        0,
        0,
        windows::Win32::Graphics::Gdi::SRCCOPY,
    );
    let _ = windows::Win32::Graphics::Gdi::GdiFlush();
    let len = (w * h * 4) as usize;
    let mut px = std::slice::from_raw_parts(bits.cast::<u8>(), len).to_vec();
    SelectObject(dc_src, old_src);
    SelectObject(dc_dst, old_dst);
    let _ = DeleteDC(dc_src);
    let _ = DeleteDC(dc_dst);
    let _ = DeleteObject(dib.into());
    let _ = &mut bih;

    // Check if alpha channel is completely zero (legacy opaque bitmap); if so, make alpha 255.
    let any_alpha = px.chunks_exact(4).any(|p| p[3] != 0);
    if !any_alpha {
        for p in px.chunks_exact_mut(4) {
            p[3] = 255;
        }
    } else {
        // Ensure premultiplied invariant (r,g,b <= a) for Direct2D.
        let already_premul = px.chunks_exact(4).all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]);
        if !already_premul {
            for p in px.chunks_exact_mut(4) {
                let a = p[3] as u32;
                p[0] = ((p[0] as u32 * a) / 255) as u8;
                p[1] = ((p[1] as u32 * a) / 255) as u8;
                p[2] = ((p[2] as u32 * a) / 255) as u8;
            }
        }
    }
    Some((w as u32, h as u32, px))
}

unsafe fn hicon_to_pbgra(hicon: HICON, size: i32) -> Option<(u32, u32, Vec<u8>)> {
    let head = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: size,
        biHeight: -size,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    let render_on = |bg: u8| -> Option<Vec<u8>> {
        let mut bits = std::ptr::null_mut();
        let dib = CreateDIBSection(
            None,
            &BITMAPINFO { bmiHeader: head, ..Default::default() },
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        )
        .ok()?;
        let slice = std::slice::from_raw_parts_mut(bits.cast::<u8>(), (size * size * 4) as usize);
        slice.fill(bg);
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, dib.into());
        let ok = DrawIconEx(dc, 0, 0, hicon, size, size, 0, None, DI_NORMAL).is_ok()
            && windows::Win32::Graphics::Gdi::GdiFlush().as_bool();
        let out = ok.then(|| slice.to_vec());
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(dib.into());
        out
    };

    let (mut black, white) = (render_on(0)?, render_on(255)?);
    for (b, w) in black.chunks_exact_mut(4).zip(white.chunks_exact(4)) {
        let a = 255u8.saturating_sub(
            w[0].saturating_sub(b[0])
                .min(w[1].saturating_sub(b[1]))
                .min(w[2].saturating_sub(b[2])),
        );
        b[3] = a;
        b[0] = b[0].min(a);
        b[1] = b[1].min(a);
        b[2] = b[2].min(a);
    }
    Some((size as u32, size as u32, black))
}

fn load_preview(path: &Path, parsing_name: &str, max_w: u32, max_h: u32) -> PreviewContent {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "ico" | "tif" | "tiff"
    ) {
        if let Some(img) = decode_image_wic(path, max_w.max(64), max_h.max(64)) {
            return img;
        }
    }

    if is_text_extension(&ext) {
        if let Some(txt) = read_text_preview(path) {
            return PreviewContent::Text(txt);
        }
    }

    // Try shell thumbnail for PDFs, videos, Office docs, etc.
    if let Some((w, h, bgra)) = load_shell_icon(parsing_name, max_w.min(256), true, false) {
        return PreviewContent::Image {
            width: w,
            height: h,
            orig_width: w,
            orig_height: h,
            bgra,
        };
    }

    PreviewContent::Empty("No preview available.".to_string())
}

fn is_text_extension(ext: &str) -> bool {
    matches!(
        ext,
        "txt"
            | "md"
            | "rs"
            | "toml"
            | "json"
            | "xml"
            | "html"
            | "htm"
            | "css"
            | "js"
            | "ts"
            | "tsx"
            | "jsx"
            | "py"
            | "c"
            | "cpp"
            | "h"
            | "hpp"
            | "cs"
            | "go"
            | "java"
            | "ps1"
            | "bat"
            | "cmd"
            | "sh"
            | "ini"
            | "cfg"
            | "conf"
            | "log"
            | "csv"
            | "yaml"
            | "yml"
            | "sql"
            | "gitignore"
            | "env"
    )
}

fn read_text_preview(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(to_long_path(path)).ok()?;
    let mut buf = vec![0u8; 64 * 1024];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    if buf.is_empty() {
        return Some(String::new());
    }
    // Check UTF-16 LE BOM
    if buf.len() >= 2 && buf[0] == 0xFF && buf[1] == 0xFE {
        let u16s: Vec<u16> = buf[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return Some(String::from_utf16_lossy(&u16s));
    }
    // Strip UTF-8 BOM if present
    let slice = buf.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&buf);
    Some(String::from_utf8_lossy(slice).into_owned())
}

fn decode_image_wic(path: &Path, max_w: u32, max_h: u32) -> Option<PreviewContent> {
    let long = to_long_path(path);
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let decoder = factory
            .CreateDecoderFromFilename(
                &HSTRING::from(long.as_os_str()),
                None,
                windows::Win32::Foundation::GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut orig_w, mut orig_h) = (0u32, 0u32);
        frame.GetSize(&mut orig_w, &mut orig_h).ok()?;
        if orig_w == 0 || orig_h == 0 {
            return None;
        }
        let scale = (max_w as f64 / orig_w as f64)
            .min(max_h as f64 / orig_h as f64)
            .min(1.0);
        let dst_w = ((orig_w as f64 * scale).round() as u32).max(1);
        let dst_h = ((orig_h as f64 * scale).round() as u32).max(1);

        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(&frame, dst_w, dst_h, WICBitmapInterpolationModeFant)
            .ok()?;

        let conv = factory.CreateFormatConverter().ok()?;
        conv.Initialize(
            &scaler,
            &GUID_WICPixelFormat32bppPBGRA,
            windows::Win32::Graphics::Imaging::WICBitmapDitherTypeNone,
            None,
            0.0,
            windows::Win32::Graphics::Imaging::WICBitmapPaletteTypeCustom,
        )
        .ok()?;

        let stride = dst_w * 4;
        let mut bgra = vec![0u8; (stride * dst_h) as usize];
        conv.CopyPixels(std::ptr::null(), stride, &mut bgra).ok()?;

        Some(PreviewContent::Image {
            width: dst_w,
            height: dst_h,
            orig_width: orig_w,
            orig_height: orig_h,
            bgra,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regression_medium_icon_queue_eviction_reports_evicted_key() {
        let mut q = VecDeque::new();
        let mut requested = std::collections::HashSet::new();
        for i in 0..4u32 {
            let key = IconKey {
                id: format!("item_{i}"),
                size: 32,
                thumbnail: true,
            };
            requested.insert(key.clone());
            let evicted = enqueue_icon_job(
                &mut q,
                IconRequest {
                    key,
                    parsing_name: format!("C:\\tmp\\item_{i}"),
                    is_dir: false,
                    generation: 1,
                },
                3,
            );
            if let Some(ev) = evicted {
                requested.remove(&ev);
            }
        }
        assert_eq!(q.len(), 3);
        let first = IconKey { id: "item_0".into(), size: 32, thumbnail: true };
        assert!(
            !requested.contains(&first),
            "evicted queue job must be removed from requested_icons so it can reload later"
        );
    }
}
