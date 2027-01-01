//! Pure Windows 11 Task View layout math (device px inside each monitor's full-screen window).
//!
//! One source of truth for GPUI card boxes and DWM live-thumbnail rectangles.

use rf_win::dock::layout::Rect;

pub const HEADER_H: f32 = 28.0;
pub const CARD_GAP_X: f32 = 20.0;
pub const CARD_GAP_Y: f32 = 24.0;
pub const PAD_X: f32 = 64.0;
pub const PAD_TOP: f32 = 56.0;
pub const PAD_BOTTOM_PLAIN: f32 = 56.0;

/// Bottom desktop strip height on the main monitor (logical px).
pub const STRIP_H: f32 = 148.0;
pub const DESK_CARD_W: f32 = 160.0;
pub const DESK_CARD_H: f32 = 96.0;
pub const DESK_LABEL_H: f32 = 26.0;
pub const DESK_GAP: f32 = 16.0;
pub const STRIP_PAD_Y: f32 = 14.0;

/// Motion duration for open/close window glide (ms).
pub const MOTION_MS: f32 = 200.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowCard {
    pub index: usize,
    /// Outer card rectangle in monitor-local device px (includes icon+title header above picture).
    pub card: Rect,
    /// Icon + title + close button bar above the live thumbnail.
    pub header: Rect,
    /// Exact rectangle for DWM `DwmUpdateThumbnailProperties` (aspect ratio preserved inside slot).
    pub thumb: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopSlot {
    /// `Some(idx)` for desktop `idx`, `None` for the trailing "New desktop" tile.
    pub desktop_index: Option<usize>,
    pub card: Rect,
    pub thumb: Rect,
    pub label: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorLayout {
    pub width: i32,
    pub height: i32,
    pub cards: Vec<WindowCard>,
    pub rows: Vec<Vec<usize>>,
    /// Empty on secondary monitors; contains desktop cards + trailing "New desktop" slot on primary.
    pub desktops: Vec<DesktopSlot>,
    pub strip_rect: Option<Rect>,
}

/// Computes ease-out cubic progress `0.0..=1.0` for `elapsed_ms` over [`MOTION_MS`].
/// When `animations` is false, always returns `1.0` immediately.
pub fn ease_progress(elapsed_ms: f32, animations: bool) -> f32 {
    if !animations || MOTION_MS <= 0.0 {
        return 1.0;
    }
    let t = (elapsed_ms / MOTION_MS).clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Linearly interpolates between `from` and `to` using `t`.
pub fn lerp_rect(from: Rect, to: Rect, t: f32) -> Rect {
    let t = t.clamp(0.0, 1.0);
    let f = |a: i32, b: i32| (a as f32 + (b - a) as f32 * t).round() as i32;
    Rect::new(f(from.left, to.left), f(from.top, to.top), f(from.right, to.right), f(from.bottom, to.bottom))
}

fn aspect_of(size: Option<(i32, i32)>) -> f32 {
    match size {
        Some((w, h)) if w > 0 && h > 0 => (w as f32 / h as f32).clamp(0.55, 2.8),
        _ => 16.0 / 10.0,
    }
}

/// Lays out `sources` (optional `(w, h)` aspect hint per window) into balanced Windows 11-style
/// rows, plus the bottom desktop strip on the primary monitor.
pub fn plan(
    monitor_w: i32,
    monitor_h: i32,
    scale: f32,
    sources: &[Option<(i32, i32)>],
    desktop_count: usize,
    primary: bool,
) -> MonitorLayout {
    let s = if scale > 0.0 { scale } else { 1.0 };
    let sp = |v: f32| (v * s).round() as i32;

    let pad_x = sp(PAD_X);
    let pad_top = sp(PAD_TOP);
    let header_h = sp(HEADER_H);
    let gap_x = sp(CARD_GAP_X);
    let gap_y = sp(CARD_GAP_Y);
    let strip_h = if primary { sp(STRIP_H) } else { 0 };
    let pad_bottom = if primary { strip_h + sp(20.0) } else { sp(PAD_BOTTOM_PLAIN) };

    let avail_w = (monitor_w - 2 * pad_x).max(160);
    let avail_h = (monitor_h - pad_top - pad_bottom).max(120);

    let n = sources.len();
    let row_count = if n == 0 {
        0
    } else if n <= 3 {
        1
    } else if n <= 8 {
        2
    } else if n <= 15 {
        3
    } else {
        (n as f32).sqrt().ceil() as usize
    };

    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut cards: Vec<WindowCard> = Vec::new();

    if row_count > 0 {
        let base = n / row_count;
        let extra = n % row_count;
        let mut cursor = 0usize;
        for r in 0..row_count {
            let count = base + usize::from(r < extra);
            rows.push((cursor..cursor + count).collect());
            cursor += count;
        }

        // Target thumbnail height fits all rows vertically with headers and gaps.
        let total_gaps_y = (row_count.saturating_sub(1) as i32) * gap_y;
        let per_row_total = ((avail_h - total_gaps_y) / row_count as i32).max(header_h + sp(60.0));
        let max_thumb_h = (per_row_total - header_h).min(sp(300.0)).max(sp(60.0));

        // Shrink row thumbnail height uniformly if any row would overflow horizontally.
        let mut thumb_h = max_thumb_h;
        for row in &rows {
            let aspect_sum: f32 = row.iter().map(|&i| aspect_of(sources[i])).sum();
            let gaps = (row.len().saturating_sub(1) as i32) * gap_x;
            let row_avail = (avail_w - gaps).max(sp(60.0)) as f32;
            if aspect_sum > 0.0 {
                let fit_h = (row_avail / aspect_sum).floor() as i32;
                thumb_h = thumb_h.min(fit_h);
            }
        }
        thumb_h = thumb_h.max(sp(48.0));

        let row_h = header_h + thumb_h;
        let total_h = row_count as i32 * row_h + total_gaps_y;
        let mut y = pad_top + ((avail_h - total_h).max(0) / 2);

        for row in &rows {
            let widths: Vec<i32> = row
                .iter()
                .map(|&i| ((thumb_h as f32 * aspect_of(sources[i])).round() as i32).max(sp(80.0)))
                .collect();
            let total_w: i32 = widths.iter().sum::<i32>() + (row.len().saturating_sub(1) as i32) * gap_x;
            let mut x = pad_x + ((avail_w - total_w).max(0) / 2);
            for (&idx, &w) in row.iter().zip(widths.iter()) {
                let card = Rect::from_xywh(x, y, w, row_h);
                let header = Rect::from_xywh(x, y, w, header_h);
                let thumb = Rect::from_xywh(x, y + header_h, w, thumb_h);
                cards.push(WindowCard { index: idx, card, header, thumb });
                x += w + gap_x;
            }
            y += row_h + gap_y;
        }
    }

    let (desktops, strip_rect) = if primary {
        let strip_top = monitor_h - strip_h;
        let srect = Rect::from_xywh(0, strip_top, monitor_w, strip_h);
        let total_slots = desktop_count.max(1) + 1; // + "New desktop"
        let max_strip_w = (monitor_w - 2 * sp(32.0)).max(sp(200.0));
        let gap = sp(DESK_GAP);
        let avail_cards = (max_strip_w - (total_slots.saturating_sub(1) as i32) * gap).max(sp(120.0));
        let card_w = sp(DESK_CARD_W).min(avail_cards / total_slots as i32).max(sp(88.0));
        let card_h = ((card_w as f32 * (DESK_CARD_H / DESK_CARD_W)).round() as i32).max(sp(56.0));
        let label_h = sp(DESK_LABEL_H);
        let slot_h = label_h + card_h;
        let total_w = total_slots as i32 * card_w + (total_slots.saturating_sub(1) as i32) * gap;
        let mut x = (monitor_w - total_w) / 2;
        let y = strip_top + sp(STRIP_PAD_Y);
        let mut slots = Vec::with_capacity(total_slots);
        for i in 0..desktop_count.max(1) {
            let label = Rect::from_xywh(x, y, card_w, label_h);
            let thumb = Rect::from_xywh(x, y + label_h, card_w, card_h);
            let card = Rect::from_xywh(x, y, card_w, slot_h);
            slots.push(DesktopSlot { desktop_index: Some(i), card, thumb, label });
            x += card_w + gap;
        }
        let label = Rect::from_xywh(x, y, card_w, label_h);
        let thumb = Rect::from_xywh(x, y + label_h, card_w, card_h);
        let card = Rect::from_xywh(x, y, card_w, slot_h);
        slots.push(DesktopSlot { desktop_index: None, card, thumb, label });
        (slots, Some(srect))
    } else {
        (Vec::new(), None)
    };

    MonitorLayout { width: monitor_w, height: monitor_h, cards, rows, desktops, strip_rect }
}

/// Moves focus inside the window grid rows (`dx`, `dy`).
pub fn move_in_rows(rows: &[Vec<usize>], current: usize, dx: i32, dy: i32) -> usize {
    if rows.is_empty() {
        return 0;
    }
    let mut r_idx = 0usize;
    let mut c_idx = 0usize;
    for (r, row) in rows.iter().enumerate() {
        if let Some(c) = row.iter().position(|&i| i == current) {
            r_idx = r;
            c_idx = c;
            break;
        }
    }
    if dy != 0 {
        let nr = (r_idx as i32 + dy).clamp(0, rows.len() as i32 - 1) as usize;
        let nc = c_idx.min(rows[nr].len().saturating_sub(1));
        return rows[nr][nc];
    }
    if dx != 0 {
        let nc = (c_idx as i32 + dx).clamp(0, rows[r_idx].len() as i32 - 1) as usize;
        return rows[r_idx][nc];
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_aspect_ratio_and_puts_header_above_thumb() {
        let l = plan(1920, 1080, 1.0, &[Some((1600, 900)), Some((800, 1200))], 2, true);
        assert_eq!(l.cards.len(), 2);
        assert_eq!(l.rows.len(), 1);
        for c in &l.cards {
            assert!(c.header.bottom <= c.thumb.top);
            assert!(c.card.bottom <= l.strip_rect.unwrap().top);
        }
        assert!(l.cards[0].thumb.width() > l.cards[1].thumb.width(), "wide window stays wider than tall window");
        assert_eq!(l.desktops.len(), 3, "two desktops plus New desktop");
        assert_eq!(l.desktops[2].desktop_index, None);
    }

    #[test]
    fn secondary_monitor_has_no_desktop_strip() {
        let l = plan(1280, 720, 1.0, &[Some((1000, 700))], 3, false);
        assert!(l.strip_rect.is_none());
        assert!(l.desktops.is_empty());
    }

    #[test]
    fn animations_off_jumps_immediately() {
        assert_eq!(ease_progress(0.0, false), 1.0);
        assert_eq!(ease_progress(0.0, true), 0.0);
        assert!((ease_progress(MOTION_MS, true) - 1.0).abs() < 1e-5);
        let a = Rect::new(0, 0, 100, 100);
        let b = Rect::new(200, 100, 400, 300);
        assert_eq!(lerp_rect(a, b, ease_progress(0.0, false)), b);
    }
}
