//! Reads what is behind our glass using DXGI Desktop Duplication.
//!
//! The duplication only exists while something needs it. A resting dock over the wallpaper keeps
//! the last picture and costs nothing; see `App::refresh_glass` for when it goes live.

use crate::gfx::{Backdrop, Gpu};
use std::time::{Duration, Instant};
use windows::core::{Interface, Result};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

#[derive(Default)]
pub struct Capture {
    dup: Option<IDXGIOutputDuplication>,
    origin: POINT,
    /// Nothing seen yet since the start.
    fresh: bool,
    scratch: Vec<RECT>,
    #[cfg(feature = "snapshot")]
    pub fake: crate::snapshot::Desktop,
}

/// One surface's request: where it is on screen and the backdrop to refresh.
pub struct Job<'a> {
    pub at: RECT,
    pub into: &'a mut Backdrop,
    pub blur: u32,
    /// Also re-measure luminance (forces a small GPU readback).
    pub measure: bool,
}

impl Job<'_> {
    /// Everything that follows from a new sharp picture.
    pub fn finish(&mut self, g: &Gpu) -> Result<()> {
        self.into.rest = None;
        let p = self.into.panes(g)?;
        g.blur(p, self.blur)?;
        if self.measure {
            self.into.luma = g.luma(&p.a)?;
        }
        Ok(())
    }
}

impl Capture {
    pub fn active(&self) -> bool {
        self.dup.is_some()
    }

    pub fn stop(&mut self) {
        self.dup = None;
    }

    /// True until a new duplication has delivered its first picture.
    pub fn waiting(&self) -> bool {
        self.fresh
    }

    /// Starts a new duplication.
    pub fn restart(&mut self, g: &Gpu) -> Result<()> {
        self.dup = None;
        self.fresh = false;
        #[cfg(feature = "snapshot")]
        if self.fake.ready() {
            return Ok(());
        }
        unsafe {
            let l = g.live()?;
            let dup = l.output.DuplicateOutput(&l.dev)?;
            let desc = dup.GetDesc();
            if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED {
                return Err(DXGI_ERROR_UNSUPPORTED.into());
            }
            let r = l.output.GetDesc()?.DesktopCoordinates;
            self.origin = POINT { x: r.left, y: r.top };
            self.dup = Some(dup);
            self.fresh = true;
        }
        Ok(())
    }

    /// Copies the newest frame into each job it touches. Returns which jobs changed.
    pub fn poll(&mut self, g: &Gpu, wait_ms: u32, all: bool, jobs: &mut [Job]) -> Result<Vec<bool>> {
        let mut changed = vec![false; jobs.len()];
        #[cfg(feature = "snapshot")]
        if self.fake.ready() {
            for job in jobs.iter_mut() {
                self.fake.fill(g, job)?;
            }
            changed.fill(all);
            return Ok(changed);
        }
        let Some(dup) = self.dup.clone() else { return Ok(changed) };
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res = None;
            let until = Instant::now() + Duration::from_millis(wait_ms as u64);
            loop {
                match dup.AcquireNextFrame(until.saturating_duration_since(Instant::now()).as_millis() as u32, &mut info, &mut res) {
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(changed),
                    Err(e) => {
                        self.dup = None; // Access lost: mode switch, secure desktop, fullscreen game...
                        return Err(e);
                    }
                    // A new duplication starts with an empty frame that was never presented: all black.
                    Ok(()) if self.fresh && info.LastPresentTime == 0 => {
                        res = None;
                        dup.ReleaseFrame()?;
                    }
                    Ok(()) => break,
                }
            }
            // The first picture is new everywhere.
            let all = all || self.fresh;
            let result = (|| -> Result<()> {
                let frame: ID3D11Texture2D = res.unwrap().cast()?;
                let mut fd = D3D11_TEXTURE2D_DESC::default();
                frame.GetDesc(&mut fd);
                let rects = if all { None } else { self.dirty(&dup, &info)? };
                for (job, hit) in jobs.iter_mut().zip(changed.iter_mut()) {
                    let (x, y) = (job.at.left - self.origin.x, job.at.top - self.origin.y);
                    let (w, h) = (job.into.w as i32, job.into.h as i32);
                    let touched = match &rects {
                        None => true,
                        Some(rs) => rs.iter().any(|r| r.left < x + w && r.right > x && r.top < y + h && r.bottom > y),
                    };
                    if !touched {
                        continue;
                    }
                    let (l, t) = (x.max(0), y.max(0));
                    let (r, b) = ((x + w).min(fd.Width as i32), (y + h).min(fd.Height as i32));
                    if r <= l || b <= t {
                        continue;
                    }
                    let bx = D3D11_BOX { left: l as u32, top: t as u32, front: 0, right: r as u32, bottom: b as u32, back: 1 };
                    g.live()?.ctx.CopySubresourceRegion(&job.into.panes(g)?.sharp.tex, 0, (l - x) as u32, (t - y) as u32, 0, &frame, 0, Some(&bx));
                    *hit = true;
                }
                Ok(())
            })();
            let _ = dup.ReleaseFrame();
            result?;
            self.fresh = false;
        }
        for (job, hit) in jobs.iter_mut().zip(&changed) {
            if *hit {
                job.finish(g)?;
            }
        }
        Ok(changed)
    }

    /// `Some(rects)` that changed since the last frame; pointer-only updates give an empty list.
    unsafe fn dirty(&mut self, dup: &IDXGIOutputDuplication, info: &DXGI_OUTDUPL_FRAME_INFO) -> Result<Option<Vec<RECT>>> {
        if info.LastPresentTime == 0 || info.TotalMetadataBufferSize == 0 {
            return Ok(Some(vec![]));
        }
        let n = info.TotalMetadataBufferSize as usize / size_of::<RECT>() + 1;
        self.scratch.resize(n, RECT::default());
        let mut out = vec![];
        let mut used = 0;
        let bytes = (n * size_of::<RECT>()) as u32;
        dup.GetFrameDirtyRects(bytes, self.scratch.as_mut_ptr(), &mut used)?;
        out.extend_from_slice(&self.scratch[..used as usize / size_of::<RECT>()]);
        let mut moves = vec![DXGI_OUTDUPL_MOVE_RECT::default(); info.TotalMetadataBufferSize as usize / size_of::<DXGI_OUTDUPL_MOVE_RECT>() + 1];
        let bytes = (moves.len() * size_of::<DXGI_OUTDUPL_MOVE_RECT>()) as u32;
        dup.GetFrameMoveRects(bytes, moves.as_mut_ptr(), &mut used)?;
        out.extend(moves[..used as usize / size_of::<DXGI_OUTDUPL_MOVE_RECT>()].iter().map(|m| m.DestinationRect));
        Ok(Some(out))
    }
}
