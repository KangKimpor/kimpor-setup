//! Geometry shared by the strip's mouse and paint surfaces. Coordinates are in pixels.

const MIN_ICON: f32 = 24.0;

pub struct Strip {
    pub left: f32,
    pub right: f32,
}

pub fn lanes(width: f32, scale: f32) -> Strip {
    Strip {
        left: (190.0 * scale).min(width * 0.22),
        right: width - (352.0 * scale).min(width * 0.42),
    }
}

/// Icons per page and the number of pages, for `icons` tray icons and `room` slots.
pub fn tray_paging(icons: usize, room: usize) -> (usize, usize) {
    if room == 0 {
        return (1, 1); // nothing is drawn, so the tray button keeps its usual job
    }
    // With a single slot the existing tray button advances through the icons.
    let per_page = if icons > room { room.saturating_sub(1).max(1) } else { room.max(1) };
    (per_page, icons.div_ceil(per_page).max(1))
}

pub fn height(icon: f32, scale: f32, glass: bool) -> f32 {
    let dips = if glass { icon + 16.0 } else { icon * 0.75 + 12.0 };
    (dips.max(42.0) * scale).round()
}

impl Strip {
    pub fn start(&self, width: f32, content: f32) -> f32 {
        ((width - content) * 0.5).clamp(self.left, (self.right - content).max(self.left))
    }

    pub fn fit_icons(&self, width: f32, scale: f32, preferred: f32, magnify: f32, items: usize) -> (f32, usize) {
        let available = self.right - self.left;
        let extra = 0.8 + (magnify - 1.0) * 3.3;
        let minimum = MIN_ICON * scale;
        let max = ((available / minimum - extra) / 1.2).floor().max(4.0) as usize;
        let slots = items.min(max).max(1) as f32;
        // Overflow keeps the launcher, Recycle Bin and next-page button on every page.
        let per_page = if items > max { max - 3 } else { usize::MAX };
        let centre_room = (width * 0.5 - self.left).min(self.right - width * 0.5) * 2.0;
        let just_centred = (centre_room / (slots * 1.2 + 0.8)).max(minimum);
        let icon = (preferred * scale).min(just_centred).min(available / (slots * 1.2 + extra)).floor().max(1.0);
        (icon, per_page)
    }

    #[cfg(test)]
    fn contains(&self, x: f32) -> bool {
        x >= self.left && x < self.right
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tray_with_no_room_has_nothing_to_page_through() {
        assert_eq!(tray_paging(5, 0), (1, 1));
        assert_eq!(tray_paging(0, 0), (1, 1));
        // One slot: the tray button walks through the icons.
        assert_eq!(tray_paging(5, 1), (1, 5));
        // Overflow gives one slot to the "more" button.
        assert_eq!(tray_paging(5, 3), (2, 3));
        assert_eq!(tray_paging(3, 3), (3, 1));
    }

    #[test]
    fn centre_is_centred_when_possible_and_stays_between_the_wings() {
        for width in [1366.0, 1920.0] {
            for scale in [1.0, 1.5] {
                let strip = lanes(width, scale);
                assert_eq!(strip.start(width, 100.0), (width - 100.0) * 0.5);
                let full = strip.right - strip.left;
                let start = strip.start(width, full);
                assert_eq!(start, strip.left);
                assert!(strip.contains(start));
                assert!(strip.contains(start + full - 1.0));
                assert!(!strip.contains(start - 1.0));
                assert!(!strip.contains(start + full));
                assert!(height(48.0, scale, true) > height(48.0, scale, false));
                for magnify in [1.0, 1.5, 2.2] {
                    let (small, page) = strip.fit_icons(width, scale, 48.0, magnify, 200);
                    let (large, roomy) = strip.fit_icons(width, scale, 48.0, magnify, 4);
                    assert!(small <= large && small >= (MIN_ICON * scale).floor());
                    assert_eq!(roomy, usize::MAX);
                    assert!(page > 0 && page < 198);
                    assert!((page + 3) as f32 * small * 1.2 <= full);
                }
            }
        }
    }
}
