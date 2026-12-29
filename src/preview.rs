//! Live window cards above a dock icon. Scroll to pick, click to raise.
//!
//! The pictures are DWM thumbnail visuals placed straight into our composition tree: they are
//! live, rounded and tilted, yet cost this process neither a copy nor a texture.

use crate::anim::{lerp, smooth, Spring};
use crate::apps;
use crate::ctx::Ctx;
use crate::gfx::*;
use crate::text::Face;
use crate::wnd::{self, Id};
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::OnceLock;
use windows::core::{Interface, Result, BOOL, HRESULT, PCSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::LibraryLoader::*;
use windows_numerics::Matrix3x2;

type CreateThumb = unsafe extern "system" fn(HWND, HWND, u32, *const DWM_THUMBNAIL_PROPERTIES, *mut c_void, *mut *mut c_void, *mut isize) -> HRESULT;
type SourceSize = unsafe extern "system" fn(HWND, BOOL, *mut SIZE) -> HRESULT;

/// Shell-private dwmapi exports (the ones Task View uses). Cards fall back to the app icon if a
/// future Windows drops them.
fn dwm() -> Option<(CreateThumb, SourceSize)> {
    static F: OnceLock<Option<(usize, usize)>> = OnceLock::new();
    let (a, b) = (*F.get_or_init(|| unsafe {
        let m = GetModuleHandleW(windows::core::w!("dwmapi.dll")).ok()?;
        Some((GetProcAddress(m, PCSTR(147 as *const u8))? as usize, GetProcAddress(m, PCSTR(162 as *const u8))? as usize))
    }))?;
    unsafe { Some((std::mem::transmute::<usize, CreateThumb>(a), std::mem::transmute::<usize, SourceSize>(b))) }
}

struct Card {
    window: HWND,
    title: String,
    /// Body size in px, title strip excluded.
    w: f32,
    h: f32,
    x: f32,
    thumb: Option<Thumb>,
    pick: Spring,
    tilt: Spring,
}

/// A registered thumbnail; dropping it tells DWM.
struct Handle(isize);

struct Thumb {
    _handle: Handle,
    /// Rounds the corners; carries the transform.
    frame: IDCompositionVisual2,
    fade: IDCompositionEffectGroup,
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = DwmUnregisterThumbnail(self.0);
        }
    }
}

pub enum Out {
    Raise(HWND),
    Close(HWND),
    Minimize(HWND),
}

pub struct Preview {
    pub hwnd: HWND,
    pub surface: Option<Surface>,
    pub win: RECT,
    /// Dock item this belongs to, by launch path.
    pub owner: Option<String>,
    cards: Vec<Card>,
    pub selected: usize,
    /// The wheel or the cursor chose a card, so a click on the icon should honour it.
    pub touched: bool,
    icon: Option<Rc<Icon>>,
    vis: Spring,
    pub open: bool,
    pub inside: bool,
    mouse: (f32, f32),
    pub dirty: bool,
}

const SIDE: f32 = 26.0;
const TITLE: f32 = 20.0;
const GAP: f32 = 12.0;
const RADIUS: f32 = 10.0;

impl Preview {
    pub fn new() -> Result<Self> {
        Ok(Self { hwnd: wnd::create(Id::Preview)?, surface: None, win: RECT::default(), owner: None, cards: vec![], selected: 0, touched: false, icon: None, vis: Spring::new(0.0, 24.0, 0.85), open: false, inside: false, mouse: (-1.0, -1.0), dirty: false })
    }

    pub fn windows(&self) -> impl Iterator<Item = HWND> + '_ {
        self.cards.iter().map(|c| c.window)
    }

    /// Shows `windows` above `anchor` (screen px, bottom centre).
    pub fn show(&mut self, ctx: &mut Ctx, owner: &str, windows: &[HWND], icon: Option<Rc<Icon>>, anchor: (f32, f32)) -> Result<()> {
        let s = ctx.scale;
        let was_open = self.surface.is_some();
        self.cards.clear();
        self.surface = None;
        // Stays that way if anything below fails.
        (self.open, self.owner) = (false, None);
        // A stable order: z-order would shuffle the cards every time one is raised.
        let mut list: Vec<HWND> = windows.iter().copied().take(8).collect();
        let front = list.first().copied();
        list.sort_by_key(|h| h.0 as isize);
        let max_w = (ctx.monitor.right - ctx.monitor.left) as f32 - 2.0 * SIDE * s;
        let mut sizes: Vec<(f32, f32)> = list
            .iter()
            .map(|h| {
                let mut z = SIZE { cx: 16, cy: 10 };
                if let Some((_, size)) = dwm() {
                    let _ = unsafe { size(*h, false.into(), &mut z) };
                }
                let ratio = (z.cx.max(1) as f32 / z.cy.max(1) as f32).clamp(0.45, 2.4);
                let h = 112.0 * s;
                let w = (h * ratio).min(212.0 * s);
                (w.round(), (w / ratio).round())
            })
            .collect();
        let total: f32 = sizes.iter().map(|z| z.0 + GAP * s).sum::<f32>() - GAP * s;
        let fit = (max_w / total).min(1.0);
        sizes.iter_mut().for_each(|z| *z = ((z.0 * fit).round(), (z.1 * fit).round()));
        let total: f32 = sizes.iter().map(|z| z.0 + GAP * s).sum::<f32>() - GAP * s;
        let tall = sizes.iter().map(|z| z.1).fold(0.0, f32::max);

        let (w, h) = (total + 2.0 * SIDE * s, tall + (TITLE + 2.0 * SIDE) * s);
        let left = (anchor.0 - w * 0.5).clamp(ctx.monitor.left as f32 - SIDE * 0.5 * s, ctx.monitor.right as f32 + SIDE * 0.5 * s - w);
        let top = anchor.1 - h + (SIDE - 14.0) * s;
        self.win = RECT { left: left as i32, top: top as i32, right: left as i32 + w.ceil() as i32, bottom: top as i32 + h.ceil() as i32 };
        let surface = Surface::new(&ctx.g, self.hwnd, w.ceil() as u32, h.ceil() as u32, false)?;
        let mut x = SIDE * s;
        for (hwnd, (cw, ch)) in list.into_iter().zip(sizes) {
            let thumb = thumbnail(ctx, self.hwnd, hwnd, cw, ch, &surface).ok();
            self.cards.push(Card { window: hwnd, title: apps::title(hwnd), w: cw, h: ch, x, thumb, pick: Spring::new(0.0, 22.0, 0.8), tilt: Spring::new(0.0, 18.0, 0.8) });
            x += cw + GAP * s;
        }
        self.selected = self.cards.iter().position(|c| Some(c.window) == front).unwrap_or(0);
        for (i, c) in self.cards.iter_mut().enumerate() {
            c.pick.set((i == self.selected) as u32 as f32);
            c.tilt.set(tilt(i, self.selected));
        }
        self.surface = Some(surface);
        self.owner = Some(owner.into());
        self.icon = icon;
        self.open = true;
        self.touched = false;
        self.inside = false;
        self.mouse = (-1.0, -1.0);
        if !was_open {
            self.vis.set(0.0);
        }
        self.vis.to = 1.0;
        self.dirty = true;
        wnd::place(self.hwnd, self.win);
        Ok(())
    }

    /// Gone at once.
    pub fn vanish(&mut self) {
        self.open = false;
        self.cards.clear();
        self.surface = None;
        self.owner = None;
        self.icon = None;
        wnd::show(self.hwnd, false);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.vis.to = 0.0;
        self.dirty = true;
    }

    pub fn current(&self) -> Option<HWND> {
        self.cards.get(self.selected).map(|c| c.window)
    }

    fn select(&mut self, i: usize) {
        self.selected = i;
        self.touched = true;
        for (j, c) in self.cards.iter_mut().enumerate() {
            c.pick.to = (j == i) as u32 as f32;
            c.tilt.to = tilt(j, i);
        }
        self.dirty = true;
    }

    pub fn on_wheel(&mut self, notches: f32) {
        let n = self.cards.len();
        if n > 1 && notches != 0.0 {
            let step = if notches < 0.0 { 1 } else { n - 1 };
            self.select((self.selected + step) % n);
        }
    }

    fn card_at(&self, x: f32) -> Option<usize> {
        self.cards.iter().position(|c| x >= c.x && x < c.x + c.w)
    }

    pub fn on_move(&mut self, sx: f32, sy: f32) {
        let (x, y) = (sx - self.win.left as f32, sy - self.win.top as f32);
        self.mouse = (x, y);
        self.inside = true;
        self.dirty = true;
        if let Some(i) = self.card_at(x).filter(|i| *i != self.selected) {
            self.select(i);
        }
    }

    pub fn on_leave(&mut self) {
        self.inside = false;
        self.mouse = (-1.0, -1.0);
        self.dirty = true;
    }

    fn lights(&self, c: &Card, s: f32) -> [(f32, f32); 2] {
        let y = self.top(c, s) + TITLE * 0.5 * s;
        [(c.x + 11.0 * s, y), (c.x + 23.0 * s, y)]
    }

    /// Top of a card's title strip; cards share a baseline.
    fn top(&self, c: &Card, s: f32) -> f32 {
        (self.win.bottom - self.win.top) as f32 - SIDE * s - c.h - TITLE * s
    }

    pub fn on_up(&mut self, s: f32, sx: f32, sy: f32) -> Option<Out> {
        let (x, y) = (sx - self.win.left as f32, sy - self.win.top as f32);
        let c = &self.cards[self.card_at(x)?];
        if y < self.top(c, s) - 6.0 * s {
            return None;
        }
        let [close, min] = self.lights(c, s);
        let near = |p: (f32, f32)| (x - p.0).hypot(y - p.1) < 6.5 * s;
        Some(if near(close) { Out::Close(c.window) } else if near(min) { Out::Minimize(c.window) } else { Out::Raise(c.window) })
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        if self.surface.is_none() {
            return false;
        }
        let mut busy = self.vis.step(dt);
        for c in &mut self.cards {
            busy |= c.pick.step(dt) | c.tilt.step(dt);
        }
        if !self.open && self.vis.x < 0.02 {
            self.vanish();
            return false;
        }
        busy
    }

    pub fn draw(&mut self, ctx: &mut Ctx) -> Result<()> {
        let Some(surface) = &self.surface else { return Ok(()) };
        let s = ctx.scale;
        let v = self.vis.x;
        let a = smooth(0.0, 0.8, v);
        let mut q = std::mem::take(&mut ctx.quads);
        q.clear();
        let glass = ctx.cfg.glass();
        let ink = ctx.ink(surface);
        let fill = if glass || ctx.dark { [0.11, 0.115, 0.13, 1.0] } else { [0.96, 0.96, 0.97, 1.0] };
        for (i, c) in self.cards.iter().enumerate() {
            let full = c.h + TITLE * s;
            let k = lerp(0.82, 1.0, v) * lerp(0.965, 1.0, c.pick.x);
            let angle = if glass { c.tilt.x * v.min(1.0) } else { 0.0 };
            // Rise out of the dock, and lift the chosen card a little.
            let cx = c.x + c.w * 0.5;
            let cy = self.top(c, s) + full * 0.5 + (1.0 - v) * 22.0 * s - c.pick.x * 5.0 * s;
            let (sin, cos) = angle.sin_cos();
            // Maps card-local px (origin at the card centre) to the surface.
            let at = |x: f32, y: f32| (cx + (x * cos - y * sin) * k, cy + (x * sin + y * cos) * k);
            let (hw, hh, r) = (c.w * 0.5, full * 0.5, (if glass { RADIUS } else { 5.0 }) * s);
            q.push(Kind::Soft, cx, cy + 5.0 * s, hw * k, hh * k, r * k, 9.0 * s, angle, [0.0, 0.0, 0.0, 0.38 * a], None);
            q.push(Kind::Fill, cx, cy, hw * k, hh * k, r * k, 0.0, angle, alpha(fill, 0.97 * a), None);
            let title = ctx.label(&c.title, Face::Semibold, 10.5, (c.w / s - 66.0).max(20.0));
            let (tx, ty) = at(0.0, -hh + TITLE * 0.5 * s);
            q.push(Kind::Mask, tx, ty, title.w * 0.5 * k, title.h * 0.5 * k, 0.0, 0.0, angle, alpha(ink, 0.92 * a), Some(&title));
            let hot = self.inside && i == self.selected;
            for (j, col) in [[1.0, 0.37, 0.34, 1.0], [1.0, 0.74, 0.18, 1.0]].into_iter().enumerate() {
                let (lx, ly) = at(-hw + (11.0 + 12.0 * j as f32) * s, -hh + TITLE * 0.5 * s);
                if glass || hot {
                    q.disc(lx, ly, 4.2 * s * k, alpha(col, a));
                }
                if hot || !glass {
                    let g = ctx.glyph(['\u{E711}', '\u{E738}'][j], 6.0);
                    q.mask_scaled(&g, lx, ly, k, alpha(if hot { [0.2, 0.05, 0.0, 1.0] } else { ink }, 0.8 * a));
                }
            }
            match (&c.thumb, &self.icon) {
                (Some(t), _) => unsafe {
                    let (ox, oy) = at(-hw, -hh + TITLE * s);
                    let m = Matrix3x2 { M11: cos * k, M12: sin * k, M21: -sin * k, M22: cos * k, M31: ox, M32: oy };
                    t.frame.SetTransform2(&m)?;
                    t.fade.SetOpacity2(a)?;
                },
                (None, Some(icon)) => {
                    let (ix, iy) = at(0.0, TITLE * 0.5 * s);
                    q.image(icon, ix, iy, 24.0 * s, 24.0 * s, 0.0, a);
                }
                _ => {}
            }
            let ring = c.pick.x.clamp(0.0, 1.0) * a;
            if self.cards.len() > 1 || self.inside {
                let w = 2.2 * s;
                q.push(Kind::Stroke, cx, cy, hw * k + w, hh * k + w, r * k + w, w, angle, alpha(if glass { WHITE } else { ctx.accent }, ring), None);
            }
        }
        let r = surface.draw(&ctx.g, &ctx.optics(), &[], &q);
        ctx.quads = q;
        unsafe { ctx.g.dcomp.Commit()? };
        self.dirty = false;
        r
    }
}

fn tilt(i: usize, selected: usize) -> f32 {
    let d = i as f32 - selected as f32;
    // Cards lean away from the chosen one, like a hand of cards.
    d.clamp(-2.0, 2.0) * 0.035
}

fn thumbnail(ctx: &Ctx, host: HWND, source: HWND, w: f32, h: f32, surface: &Surface) -> Result<Thumb> {
    let (create, _) = dwm().ok_or_else(windows::core::Error::empty)?;
    unsafe {
        let props = DWM_THUMBNAIL_PROPERTIES {
            // The last flag asks for a visual that accepts arbitrary transforms.
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | 0x0400_0000,
            rcDestination: RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 },
            opacity: 255,
            fVisible: true.into(),
            ..Default::default()
        };
        let (mut raw, mut id) = (std::ptr::null_mut(), 0isize);
        create(host, source, 2, &props, ctx.g.dcomp.as_raw(), &mut raw, &mut id).ok()?;
        let handle = Handle(id);
        if raw.is_null() {
            return Err(E_POINTER.into());
        }
        let picture = IDCompositionVisual::from_raw(raw);
        let frame = ctx.g.dcomp.CreateVisual()?;
        let clip = ctx.g.dcomp.CreateRectangleClip()?;
        let r = RADIUS * ctx.scale;
        clip.SetLeft2(0.0)?;
        clip.SetTop2(0.0)?;
        clip.SetRight2(w)?;
        clip.SetBottom2(h)?;
        clip.SetBottomLeftRadiusX2(r)?;
        clip.SetBottomLeftRadiusY2(r)?;
        clip.SetBottomRightRadiusX2(r)?;
        clip.SetBottomRightRadiusY2(r)?;
        frame.SetClip(&clip)?;
        frame.SetBorderMode(DCOMPOSITION_BORDER_MODE_SOFT)?;
        let fade = ctx.g.dcomp.CreateEffectGroup()?;
        fade.SetOpacity2(0.0)?;
        frame.SetEffect(&fade)?;
        frame.AddVisual(&picture, true, None)?;
        surface.root.AddVisual(&frame, true, None)?;
        Ok(Thumb { _handle: handle, frame, fade })
    }
}
