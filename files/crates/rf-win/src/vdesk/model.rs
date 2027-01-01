//! Pure virtual desktop membership & family model.
//!
//! Tracks windows by **ownership family** (root owner + owned popups and dialogs), separate from
//! Alt+Tab's one-entry collapsing. No Win32 calls live here.

use std::collections::{HashMap, HashSet};

/// How many times a hidden window may show itself again *without* taking the foreground before we
/// give up hiding it and leave its whole family on all desktops.
pub const MAX_RESHOWS: u8 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Desktop {
    pub id: u64,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackedWindow {
    pub hwnd: isize,
    /// `Some(id)` for a single desktop, `None` for all desktops.
    pub desktop: Option<u64>,
    /// Immediate Win32 owner (`GW_OWNER`), if any.
    pub owner: Option<isize>,
    /// Root owner of the ownership family (equals `hwnd` for an unowned window).
    /// Store app frames (`ApplicationFrameWindow`) are separate families even with a shared pid.
    pub family: isize,
    /// Explicitly shown on all desktops by the user.
    pub pinned: bool,
    /// Could not be managed (elevated, marker failed, identity missing, or runaway reshow).
    pub unhideable: bool,
    /// True only while *we* hid this window via the service.
    pub hidden_by_us: bool,
    /// True if the window was actually visible when its family was hidden (skip invisible popups on restore).
    pub was_visible: bool,
    /// Recorded when hidden so restore uses `SW_SHOWMINNOACTIVE` for minimized windows.
    pub was_minimized: bool,
    /// Recorded when hidden so topmost state is preserved and verifiable.
    pub topmost: bool,
    /// How many times the window re-showed itself without taking foreground while hidden.
    pub reshow_count: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchPlan {
    pub from: u64,
    pub to: u64,
    /// Windows to hide (families leaving `from`), dialogs before owners.
    pub to_hide: Vec<isize>,
    /// Windows to show (families arriving on `to` or all), **owners before dialogs**.
    pub to_show: Vec<isize>,
    /// Remembered front window on `to` (caller resolves to its last enabled popup); `None` = desktop.
    pub activate: Option<isize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosePlan {
    pub closed: u64,
    pub moved_to: u64,
    pub moved_windows: Vec<isize>,
    /// Windows moved onto the CURRENT desktop that are currently hidden and must be shown (owners before dialogs).
    pub to_show: Vec<isize>,
    pub switch: Option<SwitchPlan>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReshowAction {
    Ignore,
    SwitchToWindow(SwitchPlan),
    KeepShown,
    Rehide,
    /// Leave the entire family visible on all desktops (returns any siblings that need showing back).
    LeaveFamilyOnAllDesktops { show_siblings: Vec<isize> },
}

#[derive(Clone, Debug)]
pub struct DesktopModel {
    desktops: Vec<Desktop>,
    current: u64,
    next_id: u64,
    windows: HashMap<isize, TrackedWindow>,
    /// Per-desktop remembered focus (front window).
    last_active: HashMap<u64, isize>,
    /// Per-desktop recent window order (most recent first).
    mru: HashMap<u64, Vec<isize>>,
}

impl Default for DesktopModel {
    fn default() -> Self {
        Self::new()
    }
}

impl DesktopModel {
    pub fn new() -> Self {
        Self {
            desktops: vec![Desktop { id: 1, name: "Desktop 1".to_string() }],
            current: 1,
            next_id: 2,
            windows: HashMap::new(),
            last_active: HashMap::new(),
            mru: HashMap::new(),
        }
    }

    pub fn from_saved(desktops: Vec<Desktop>, current: u64) -> Self {
        let mut clean: Vec<Desktop> = Vec::new();
        let mut seen = HashSet::new();
        let mut max_id = 0u64;
        for d in desktops {
            if d.id == 0 || !seen.insert(d.id) {
                continue;
            }
            let name = d.name.trim().to_string();
            let name = if name.is_empty() { format!("Desktop {}", d.id) } else { name };
            max_id = max_id.max(d.id);
            clean.push(Desktop { id: d.id, name });
        }
        if clean.is_empty() {
            return Self::new();
        }
        let current = if clean.iter().any(|d| d.id == current) { current } else { clean[0].id };
        Self {
            desktops: clean,
            current,
            next_id: max_id.saturating_add(1),
            windows: HashMap::new(),
            last_active: HashMap::new(),
            mru: HashMap::new(),
        }
    }

    pub fn desktops(&self) -> &[Desktop] {
        &self.desktops
    }

    pub fn current(&self) -> u64 {
        self.current
    }

    pub fn current_index(&self) -> usize {
        self.desktops.iter().position(|d| d.id == self.current).unwrap_or(0)
    }

    pub fn current_name(&self) -> &str {
        self.desktop_name(self.current).unwrap_or("Desktop 1")
    }

    pub fn desktop_name(&self, id: u64) -> Option<&str> {
        self.desktops.iter().find(|d| d.id == id).map(|d| d.name.as_str())
    }

    pub fn has_desktop(&self, id: u64) -> bool {
        self.desktops.iter().any(|d| d.id == id)
    }

    pub fn window(&self, hwnd: isize) -> Option<&TrackedWindow> {
        self.windows.get(&hwnd)
    }

    pub fn windows(&self) -> impl Iterator<Item = &TrackedWindow> {
        self.windows.values()
    }

    fn next_default_name(&self) -> String {
        for n in 1u64.. {
            let candidate = format!("Desktop {n}");
            if !self.desktops.iter().any(|d| d.name == candidate) {
                return candidate;
            }
        }
        format!("Desktop {}", self.next_id)
    }

    pub fn new_desktop(&mut self, name: Option<String>) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let name = name
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| self.next_default_name());
        self.desktops.push(Desktop { id, name });
        id
    }

    pub fn rename_desktop(&mut self, id: u64, name: &str) -> bool {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(d) = self.desktops.iter_mut().find(|d| d.id == id) else {
            return false;
        };
        if d.name == trimmed {
            return false;
        }
        d.name = trimmed.to_string();
        true
    }

    pub fn reorder_desktop(&mut self, id: u64, to_index: usize) -> bool {
        let Some(from) = self.desktops.iter().position(|d| d.id == id) else {
            return false;
        };
        let to = to_index.min(self.desktops.len() - 1);
        if from == to {
            return false;
        }
        let d = self.desktops.remove(from);
        self.desktops.insert(to, d);
        true
    }

    pub fn close_desktop(&mut self, id: u64) -> Option<ClosePlan> {
        if self.desktops.len() <= 1 {
            return None;
        }
        let idx = self.desktops.iter().position(|d| d.id == id)?;
        let neighbor = if idx > 0 { self.desktops[idx - 1].id } else { self.desktops[idx + 1].id };
        let mut moved_windows = Vec::new();
        for w in self.windows.values_mut() {
            if w.desktop == Some(id) {
                w.desktop = Some(neighbor);
                moved_windows.push(w.hwnd);
            }
        }
        if let Some(prev_active) = self.last_active.remove(&id) {
            self.last_active.entry(neighbor).or_insert(prev_active);
        }
        if let Some(old_mru) = self.mru.remove(&id) {
            let target_mru = self.mru.entry(neighbor).or_default();
            for h in old_mru {
                if !target_mru.contains(&h) {
                    target_mru.push(h);
                }
            }
        }
        let switch = if self.current == id {
            let plan = self.build_switch_plan(self.current, neighbor);
            self.current = neighbor;
            Some(plan)
        } else {
            None
        };
        // Finding 12: when closing a non-current desktop whose windows move onto the CURRENT desktop,
        // those hidden windows must be shown right away (owners before dialogs).
        let mut to_show = Vec::new();
        if switch.is_none() && neighbor == self.current {
            for &h in &moved_windows {
                if let Some(w) = self.windows.get(&h)
                    && w.hidden_by_us
                    && w.was_visible
                {
                    to_show.push(h);
                }
            }
            self.sort_owners_first(&mut to_show);
        }
        self.desktops.remove(idx);
        Some(ClosePlan { closed: id, moved_to: neighbor, moved_windows, to_show, switch })
    }

    /// Computes the root owner (cycle-safe) for a window given its immediate owner.
    fn compute_family(&self, hwnd: isize, owner: Option<isize>) -> isize {
        let mut cur = owner.filter(|&o| o != 0 && o != hwnd).unwrap_or(hwnd);
        let mut seen = HashSet::new();
        seen.insert(hwnd);
        let mut root = hwnd;
        if cur != hwnd {
            root = cur;
            while seen.insert(cur) {
                root = cur;
                match self.windows.get(&cur).and_then(|w| w.owner) {
                    Some(next) if next != 0 && next != cur => cur = next,
                    _ => break,
                }
            }
        }
        root
    }

    /// Depth of a window in its owner chain (0 for root owner, 1 for dialog owned by root, etc.).
    pub fn owner_depth(&self, hwnd: isize) -> usize {
        let mut depth = 0usize;
        let mut cur = hwnd;
        let mut seen = HashSet::new();
        while seen.insert(cur) {
            match self.windows.get(&cur).and_then(|w| w.owner) {
                Some(o) if o != 0 && o != cur => {
                    depth += 1;
                    cur = o;
                }
                _ => break,
            }
        }
        depth
    }

    /// Sorts window handles **owners before dialogs** (ascending depth, then handle).
    pub fn sort_owners_first(&self, hwnds: &mut [isize]) {
        hwnds.sort_by_key(|&h| (self.owner_depth(h), h));
    }

    /// Sorts window handles **dialogs before owners** (descending depth, then handle).
    pub fn sort_dialogs_first(&self, hwnds: &mut [isize]) {
        hwnds.sort_by_key(|&h| (std::cmp::Reverse(self.owner_depth(h)), h));
    }

    /// Returns every tracked window in the same ownership family as `hwnd`.
    pub fn family_members(&self, hwnd: isize) -> Vec<isize> {
        let family = self.windows.get(&hwnd).map(|w| w.family).unwrap_or(hwnd);
        let mut members: Vec<isize> = self.windows.values().filter(|w| w.family == family).map(|w| w.hwnd).collect();
        self.sort_owners_first(&mut members);
        members
    }

    fn family_is_unhideable(&self, family: isize) -> bool {
        self.windows.values().any(|w| w.family == family && w.unhideable)
    }

    fn family_desktop(&self, family: isize) -> Option<Option<u64>> {
        if self.family_is_unhideable(family) {
            return Some(None);
        }
        self.windows.get(&family).map(|w| w.desktop).or_else(|| self.windows.values().find(|w| w.family == family).map(|w| w.desktop))
    }

    /// Tracks a window (or updates its metadata). Owned windows always join their root owner's
    /// family and inherit its desktop (and `unhideable` status if any member cannot be managed).
    pub fn track_window(&mut self, hwnd: isize, owner: Option<isize>, on_all: bool, visible: bool, minimized: bool, topmost: bool) -> Option<u64> {
        if hwnd == 0 {
            return None;
        }
        let clean_owner = owner.filter(|&o| o != 0 && o != hwnd);
        let family = self.compute_family(hwnd, clean_owner);
        let family_unhideable = self.family_is_unhideable(family);

        if let Some(existing) = self.windows.get_mut(&hwnd) {
            existing.owner = clean_owner;
            existing.family = family;
            if visible {
                existing.was_visible = true;
            }
            existing.was_minimized = minimized;
            existing.topmost = topmost;
            if family_unhideable {
                existing.unhideable = true;
                existing.desktop = None;
                existing.pinned = false;
            }
            return existing.desktop;
        }

        let inherited = if family != hwnd { self.family_desktop(family) } else { None };
        let desktop = if family_unhideable {
            None
        } else if let Some(d) = inherited {
            d
        } else if on_all {
            None
        } else {
            Some(self.current)
        };

        self.windows.insert(
            hwnd,
            TrackedWindow {
                hwnd,
                desktop,
                owner: clean_owner,
                family,
                pinned: on_all && !family_unhideable,
                unhideable: family_unhideable,
                hidden_by_us: false,
                was_visible: visible,
                was_minimized: minimized,
                topmost,
                reshow_count: 0,
            },
        );
        // Recompute all families so out-of-order nested owners converge to their true root (M7).
        self.recompute_families();
        desktop
    }

    /// Recomputes every tracked window's root-owner family (cycle-safe, handles arbitrary order).
    pub fn recompute_families(&mut self) {
        let pairs: Vec<(isize, Option<isize>)> = self.windows.values().map(|w| (w.hwnd, w.owner)).collect();
        let new_families: Vec<(isize, isize)> = pairs.into_iter().map(|(h, o)| (h, self.compute_family(h, o))).collect();
        let mut unhideable_families = HashSet::new();
        for (h, f) in &new_families {
            if self.windows.get(h).is_some_and(|w| w.unhideable) {
                unhideable_families.insert(*f);
            }
        }
        for (h, f) in new_families {
            if let Some(w) = self.windows.get_mut(&h) {
                w.family = f;
                if unhideable_families.contains(&f) {
                    w.unhideable = true;
                    if !w.hidden_by_us {
                        w.desktop = None;
                        w.pinned = false;
                    }
                }
            }
        }
    }

    /// Takes over a window that a host before us has hidden and that could not be shown yet: it belongs to the current desktop, and
    /// stays "hidden by us" until it is back.
    pub fn adopt_hidden(&mut self, hwnd: isize, owner: Option<isize>, minimized: bool, topmost: bool) {
        self.track_window(hwnd, owner, false, true, minimized, topmost);
        let current = self.current;
        if let Some(w) = self.windows.get_mut(&hwnd) {
            w.desktop = Some(current);
            w.hidden_by_us = true;
        }
    }

    pub fn untrack_window(&mut self, hwnd: isize) -> Option<TrackedWindow> {
        self.last_active.retain(|_, &mut h| h != hwnd);
        for list in self.mru.values_mut() {
            list.retain(|&h| h != hwnd);
        }
        self.windows.remove(&hwnd)
    }

    /// Moves the **entire family** of `hwnd` to `target` (`None` = all desktops).
    /// If any member of the family is unhideable, the whole family stays on all desktops.
    pub fn move_window(&mut self, hwnd: isize, target: Option<u64>) -> Option<Vec<isize>> {
        let family = self.windows.get(&hwnd)?.family;
        if let Some(id) = target
            && !self.has_desktop(id)
        {
            return None;
        }
        if self.family_is_unhideable(family) {
            return Some(Vec::new());
        }
        let mut members = self.family_members(hwnd);
        for &h in &members {
            if let Some(w) = self.windows.get_mut(&h) {
                let prev = w.desktop;
                w.desktop = target;
                w.pinned = target.is_none();
                if let Some(old) = prev
                    && target != Some(old)
                {
                    if self.last_active.get(&old) == Some(&h) {
                        self.last_active.remove(&old);
                    }
                    if let Some(list) = self.mru.get_mut(&old) {
                        list.retain(|&x| x != h);
                    }
                }
            }
        }
        if target.is_some() {
            self.sort_dialogs_first(&mut members);
        }
        Some(members)
    }

    pub fn pin_window(&mut self, hwnd: isize, all: bool) -> Option<Vec<isize>> {
        let target = if all { None } else { Some(self.current) };
        self.move_window(hwnd, target)
    }

    /// Marks the **entire ownership family** of `hwnd` as unhideable and returns any members
    /// that were previously hidden by us (sorted owners-first) so the caller shows them right back.
    /// H8: keeps `hidden_by_us` and `desktop` intact on still-hidden members until confirmed visible!
    pub fn mark_family_unhideable(&mut self, hwnd: isize) -> Vec<isize> {
        let family = self.windows.get(&hwnd).map(|w| w.family).unwrap_or(hwnd);
        let mut show_siblings = Vec::new();
        for w in self.windows.values_mut() {
            if w.family == family {
                w.unhideable = true;
                if w.hidden_by_us {
                    show_siblings.push(w.hwnd);
                } else {
                    w.desktop = None;
                    w.pinned = false;
                }
            }
        }
        self.sort_owners_first(&mut show_siblings);
        show_siblings
    }

    /// Clears `desktop` and `pinned` once an unhideable window is confirmed visible.
    pub fn finalize_unhideable_shown(&mut self, hwnd: isize) {
        if let Some(w) = self.windows.get_mut(&hwnd) {
            w.hidden_by_us = false;
            w.was_visible = true;
            if w.unhideable {
                w.desktop = None;
                w.pinned = false;
            }
        }
    }

    pub fn mark_hidden(&mut self, hwnd: isize, visible: bool, minimized: bool, topmost: bool) {
        if let Some(w) = self.windows.get_mut(&hwnd) {
            w.hidden_by_us = true;
            w.was_visible = visible;
            w.was_minimized = minimized;
            w.topmost = topmost;
        }
    }

    /// The window's own program has hidden it (closed to the tray, a dialog that is done).
    pub fn note_app_hid(&mut self, hwnd: isize) {
        if let Some(w) = self.windows.get_mut(&hwnd) {
            w.was_visible = false;
        }
    }

    pub fn mark_shown(&mut self, hwnd: isize) {
        if let Some(w) = self.windows.get_mut(&hwnd) {
            w.hidden_by_us = false;
            w.reshow_count = 0;
        }
    }

    pub fn is_hidden_by_us(&self, hwnd: isize) -> bool {
        self.windows.get(&hwnd).is_some_and(|w| w.hidden_by_us)
    }

    pub fn hidden_hwnds(&self) -> Vec<isize> {
        let mut v: Vec<isize> = self.windows.values().filter(|w| w.hidden_by_us).map(|w| w.hwnd).collect();
        self.sort_owners_first(&mut v);
        v
    }

    pub fn is_visible_on(&self, desktop_id: u64, hwnd: isize) -> bool {
        match self.windows.get(&hwnd) {
            Some(w) => w.desktop.is_none() || w.desktop == Some(desktop_id) || w.unhideable,
            None => true,
        }
    }

    pub fn is_on_current_desktop(&self, hwnd: isize) -> bool {
        self.is_visible_on(self.current, hwnd)
    }

    pub fn is_on_all_desktops(&self, hwnd: isize) -> bool {
        self.windows.get(&hwnd).is_some_and(|w| w.desktop.is_none() || w.unhideable)
    }

    pub fn desktop_of(&self, hwnd: isize) -> Option<Option<u64>> {
        self.windows.get(&hwnd).map(|w| if w.unhideable { None } else { w.desktop })
    }

    pub fn windows_on(&self, desktop_id: u64) -> Vec<isize> {
        self.windows
            .values()
            .filter(|w| w.desktop.is_none() || w.desktop == Some(desktop_id) || w.unhideable)
            .map(|w| w.hwnd)
            .collect()
    }

    pub fn active_on(&self, desktop_id: u64) -> Option<isize> {
        let h = *self.last_active.get(&desktop_id)?;
        let w = self.windows.get(&h)?;
        (w.desktop == Some(desktop_id) || w.desktop.is_none() || w.unhideable).then_some(h)
    }

    /// Recent window order on `desktop_id`, most recently focused first.
    pub fn mru_on(&self, desktop_id: u64) -> Vec<isize> {
        self.mru
            .get(&desktop_id)
            .map(|list| {
                list.iter()
                    .copied()
                    .filter(|&h| self.is_visible_on(desktop_id, h) && self.windows.contains_key(&h))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn remember_active(&mut self, desktop_id: u64, hwnd: isize) {
        if hwnd == 0 || !self.has_desktop(desktop_id) {
            return;
        }
        self.last_active.insert(desktop_id, hwnd);
        let list = self.mru.entry(desktop_id).or_default();
        list.retain(|&h| h != hwnd);
        list.insert(0, hwnd);
    }

    fn build_switch_plan(&self, from: u64, to: u64) -> SwitchPlan {
        let mut to_hide = Vec::new();
        let mut to_show = Vec::new();
        for w in self.windows.values() {
            let visible_on_to = w.desktop.is_none() || w.desktop == Some(to) || w.unhideable;
            if visible_on_to {
                if w.hidden_by_us && w.was_visible {
                    to_show.push(w.hwnd);
                }
            } else if !w.unhideable && !w.hidden_by_us && w.desktop == Some(from) {
                to_hide.push(w.hwnd);
            }
        }
        // Hide dialogs before owners; show owners before dialogs.
        self.sort_dialogs_first(&mut to_hide);
        self.sort_owners_first(&mut to_show);
        let activate = self.active_on(to);
        SwitchPlan { from, to, to_hide, to_show, activate }
    }

    pub fn switch_to(&mut self, id: u64) -> Option<SwitchPlan> {
        if id == self.current || !self.has_desktop(id) {
            return None;
        }
        let plan = self.build_switch_plan(self.current, id);
        self.current = id;
        Some(plan)
    }

    pub fn switch_dir(&mut self, delta: i32) -> Option<SwitchPlan> {
        let cur = self.current_index() as i64;
        let max = (self.desktops.len() as i64) - 1;
        let next_idx = (cur + i64::from(delta)).clamp(0, max) as usize;
        let next_id = self.desktops[next_idx].id;
        self.switch_to(next_id)
    }

    pub fn on_foreground(&mut self, hwnd: isize) -> Option<SwitchPlan> {
        let desk = self.windows.get(&hwnd)?.desktop;
        match desk {
            Some(d) if d != self.current && self.has_desktop(d) => {
                self.remember_active(d, hwnd);
                self.switch_to(d)
            }
            _ => {
                self.remember_active(self.current, hwnd);
                None
            }
        }
    }

    pub fn on_window_shown(&mut self, hwnd: isize, is_foreground: bool) -> ReshowAction {
        let (hidden_by_us, unhideable, desk) = match self.windows.get(&hwnd) {
            Some(w) => (w.hidden_by_us, w.unhideable, w.desktop),
            None => return ReshowAction::Ignore,
        };
        if !hidden_by_us || unhideable {
            return ReshowAction::Ignore;
        }
        if is_foreground {
            if let Some(w) = self.windows.get_mut(&hwnd) {
                w.hidden_by_us = false;
                w.was_visible = true;
                w.reshow_count = 0;
            }
            if let Some(d) = desk
                && d != self.current
                && self.has_desktop(d)
            {
                self.remember_active(d, hwnd);
                if let Some(plan) = self.switch_to(d) {
                    return ReshowAction::SwitchToWindow(plan);
                }
            }
            self.remember_active(self.current, hwnd);
            return ReshowAction::KeepShown;
        }
        let count = {
            let w = self.windows.get_mut(&hwnd).unwrap();
            w.reshow_count = w.reshow_count.saturating_add(1);
            w.reshow_count
        };
        if count <= MAX_RESHOWS {
            ReshowAction::Rehide
        } else {
            let show_siblings = self.mark_family_unhideable(hwnd);
            ReshowAction::LeaveFamilyOnAllDesktops { show_siblings }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_with_one_desktop_and_never_drops_below_one() {
        let mut m = DesktopModel::new();
        assert_eq!(m.desktops().len(), 1);
        assert!(m.close_desktop(1).is_none());
    }

    #[test]
    fn family_restores_owners_before_dialogs_and_hides_dialogs_before_owners() {
        let mut m = DesktopModel::new();
        let d2 = m.new_desktop(None);
        m.track_window(100, None, false, true, false, false);
        m.track_window(101, Some(100), false, true, false, false);
        m.track_window(102, Some(101), false, true, false, false);
        m.track_window(103, Some(100), false, false, false, false); // invisible helper popup

        let leave = m.switch_to(d2).unwrap();
        assert_eq!(leave.to_hide, vec![102, 101, 103, 100], "hide deeper dialogs before owners");
        for h in leave.to_hide {
            let vis = h != 103;
            m.mark_hidden(h, vis, false, false);
        }

        let back = m.switch_to(1).unwrap();
        assert_eq!(back.to_show, vec![100, 101, 102], "show owners before dialogs and skip invisible popups");
    }

    #[test]
    fn elevated_member_keeps_whole_family_on_all_desktops() {
        let mut m = DesktopModel::new();
        let d2 = m.new_desktop(None);
        m.track_window(10, None, false, true, false, false);
        m.track_window(11, Some(10), false, true, false, false);
        m.mark_hidden(10, true, false, false);

        // Dialog 11 refuses to hide (e.g. elevated / marker failed).
        let siblings = m.mark_family_unhideable(11);
        assert_eq!(siblings, vec![10], "already-hidden owner must be shown back");
        assert!(m.is_on_all_desktops(10));
        assert!(m.is_on_all_desktops(11));

        let plan = m.switch_to(d2).unwrap();
        assert!(plan.to_hide.is_empty());
    }

    #[test]
    fn store_app_frames_with_same_pid_are_separate_families() {
        let mut m = DesktopModel::new();
        let d2 = m.new_desktop(None);
        m.track_window(200, None, false, true, false, false);
        m.switch_to(d2);
        m.track_window(300, None, false, true, false, false);
        assert_eq!(m.desktop_of(200), Some(Some(1)));
        assert_eq!(m.desktop_of(300), Some(Some(d2)));
        assert_ne!(m.window(200).unwrap().family, m.window(300).unwrap().family);
    }

    #[test]
    fn keeps_per_desktop_focus_and_mru_order() {
        let mut m = DesktopModel::new();
        m.track_window(1, None, false, true, false, false);
        m.track_window(2, None, false, true, false, false);
        m.track_window(3, None, false, true, false, false);
        m.on_foreground(1);
        m.on_foreground(2);
        m.on_foreground(3);
        assert_eq!(m.mru_on(1), vec![3, 2, 1]);
        assert_eq!(m.active_on(1), Some(3));

        let d2 = m.new_desktop(None);
        m.switch_to(d2);
        m.track_window(10, None, false, true, false, false);
        m.track_window(11, None, false, true, false, false);
        m.on_foreground(10);
        m.on_foreground(11);
        assert_eq!(m.mru_on(d2), vec![11, 10]);
        assert_eq!(m.mru_on(1), vec![3, 2, 1]);
    }

    #[test]
    fn reshow_without_foreground_rehides_then_leaves_whole_family_on_all() {
        let mut m = DesktopModel::new();
        m.track_window(50, None, false, true, false, false);
        m.track_window(51, Some(50), false, true, false, false);
        let d2 = m.new_desktop(None);
        m.switch_to(d2);
        m.mark_hidden(50, true, false, false);
        m.mark_hidden(51, true, false, false);

        for _ in 0..MAX_RESHOWS {
            assert_eq!(m.on_window_shown(51, false), ReshowAction::Rehide);
        }
        assert_eq!(
            m.on_window_shown(51, false),
            ReshowAction::LeaveFamilyOnAllDesktops { show_siblings: vec![50, 51] }
        );
        assert!(m.is_on_all_desktops(50));
        assert!(m.is_on_all_desktops(51));
    }

    #[test]
    fn closing_desktop_moves_windows_and_mru_to_neighbor() {
        let mut m = DesktopModel::new();
        let d2 = m.new_desktop(None);
        let d3 = m.new_desktop(None);
        m.track_window(10, None, false, true, false, false);
        m.on_foreground(10);
        m.switch_to(d2);
        m.track_window(20, None, false, true, false, false);
        m.on_foreground(20);
        m.switch_to(d3);
        m.track_window(30, None, false, true, false, false);
        m.on_foreground(30);

        let plan = m.close_desktop(d3).unwrap();
        assert_eq!(plan.moved_to, d2);
        assert_eq!(m.current(), d2);
        assert_eq!(m.desktop_of(30), Some(Some(d2)));
        assert_eq!(m.mru_on(d2), vec![20, 30]);

        m.switch_to(1);
        let plan2 = m.close_desktop(1).unwrap();
        assert_eq!(plan2.moved_to, d2);
        assert_eq!(m.desktop_of(10), Some(Some(d2)));
    }

    #[test]
    fn finding_12_closing_non_current_desktop_shows_windows_moved_to_current() {
        let mut m = DesktopModel::new();
        let d2 = m.new_desktop(None);
        m.track_window(10, None, false, true, false, false);
        m.switch_to(d2);
        m.track_window(20, None, false, true, false, false);
        m.track_window(21, Some(20), false, true, false, false);
        m.mark_hidden(20, true, false, false);
        m.mark_hidden(21, true, false, false);

        // Stay on Desktop 1, close Desktop 2: its windows move to Desktop 1 (current) and MUST be shown!
        m.switch_to(1);
        let plan = m.close_desktop(d2).unwrap();
        assert!(plan.switch.is_none());
        assert_eq!(plan.moved_to, 1);
        assert_eq!(plan.to_show, vec![20, 21], "owner before dialog");
    }

    #[test]
    fn m7_out_of_order_nested_owners_converge_to_one_family() {
        let mut m = DesktopModel::new();
        // Child (3) discovered first, then middle (2), then root (1): all must share root family 1.
        m.track_window(3, Some(2), false, true, false, false);
        m.track_window(2, Some(1), false, true, false, false);
        m.track_window(1, None, false, true, false, false);
        assert_eq!(m.family_members(3), vec![1, 2, 3]);
        assert_eq!(m.family_members(1), vec![1, 2, 3]);
        m.mark_family_unhideable(3);
        assert!(m.is_on_all_desktops(1));
        assert!(m.is_on_all_desktops(2));
        assert!(m.is_on_all_desktops(3));
    }
}
