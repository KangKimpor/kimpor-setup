//! The clock's panel: what opens above the right island when its clock is clicked (`panel.rs` opens, places and closes it; this is what
//! is inside). About 340 logical px wide, on HyperGlass, in the look of the control centre's.
//!
//! Top to bottom: today's long date; the month with the buttons to the month before and after (a click on the month's name goes back to
//! today); the month grid (six rows, the week starts on the user's own first day, today filled with the accent, the days of the
//! neighbouring months dimmed, optional ISO week numbers); the time WITH SECONDS; and "Tarih ve saat ayarları", which opens Windows' page for it.
//!
//! THE EVENTS. With a published calendar's address in Settings › Dock (`cal_feed.rs`), the days with events have a dot under their
//! number, and the chosen day's events are listed under the grid (whole-day ones first, then by time; three at most and how many
//! more). Without one the panel is as before and nothing is fetched. With several addresses each calendar has a colour of its own (the
//! one written after its address, or one of ours, the first calendar's being the accent): a day has a dot for each calendar with an event on it, and each event in the list has its calendar's dot
//! (issue 3589: a lunar calendar has an event every day, and its dots hid the public holidays of the other one).
//!
//! NOT IN THIS VERSION: other time zones, alarms.
//!
//! THE KEYBOARD. The arrow keys move the chosen day (left and right a day, up and down a week), Page Up and Page Down a month, Home
//! goes to today, Escape closes. Tab visits the two month buttons, the month's name and the settings link. The arithmetic is
//! `rf_win::dock::calendar` (pure and tested); [`CalModel`] below holds the chosen day and today.
//!
//! WHAT RUNS. The seconds tick only while the panel is open: one task, ended when the panel is hidden, that wakes at each second.
//! Closed, the panel costs nothing (its window is made at the first click and kept hidden after that).

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use futures::StreamExt;
use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::apps::App as AppEntry;
use rf_win::dock::calendar::{self, CalendarLocale, Date, Grid, Key};
use rf_win::dock::clock;
use rf_win::dock::panel::{self as geo, CloseCause};
use rf_win::dock::startapps;
use rf_win::toasts::listener::{self, Watch};
use rf_win::toasts::mute::SetOutcome;
use rf_win::toasts::{self, Group, Snapshot};

use super::cal_feed::FeedDay;
use super::icons::{self, IconCache};
use super::notif_state;
use super::panel_parts::{self, Look};
use crate::glass_watch::{self, PopupGlass};
use crate::t;

/// The panel's width, logical px.
pub const WIDTH: f32 = 340.0;
const PAD: f32 = 16.0;
const CELL_H: f32 = 36.0;
const WEEK_W: f32 = 28.0;
const DATE_H: f32 = 28.0;
const NAV_H: f32 = 36.0;
const HEAD_H: f32 = 24.0;
const TIME_H: f32 = 52.0;
const LINK_H: f32 = 40.0;
const GAP: f32 = 8.0;
/// A line of one of Windows' additional clocks, under the time.
const OTHER_H: f32 = 22.0;
/// The events of the chosen day: this many lines at most, each this tall (`cal_feed.rs`; only with a calendar's address).
const AGENDA_LINES: usize = 3;
const AGENDA_LINE_H: f32 = 22.0;
const AGENDA_H: f32 = AGENDA_LINES as f32 * AGENDA_LINE_H + AGENDA_LINE_H;
/// The widths in a line of the list: the time's, the place's at most, and the calendar's dot.
const WHEN_W: f32 = 52.0;
const PLACE_W: f32 = 90.0;
const DOT: f32 = 4.0;
/// The panel's text size.
const TEXT: f32 = 13.0;

/// The dots under a day's number: this many calendars at most (more would not fit in the day's circle).
const MAX_DOTS: usize = 3;

/// The calendars with an event on each day, in the setting's order.
fn marks(days: &[FeedDay]) -> HashMap<Date, Vec<usize>> {
    let mut out: HashMap<Date, Vec<usize>> = HashMap::new();
    for d in days {
        let day = &d.event.day;
        if let Some(date) = Date::new(chrono::Datelike::year(day), chrono::Datelike::month(day) as u8, chrono::Datelike::day(day) as u8) {
            out.entry(date).or_default().extend(&d.feeds);
        }
    }
    for feeds in out.values_mut() {
        feeds.sort_unstable();
        feeds.dedup();
    }
    out
}

/// The colours of the calendars after the first: orange, green, purple, red, blue (the app's tag colours).
const FEED_COLOURS: [u32; 5] = [0xFF9F0A, 0x30D158, 0xBF5AF2, 0xFF453A, 0x0A84FF];

/// The colour of each calendar, in the setting's order: the one the user wrote (`chosen`), else the accent for the first and the next
/// of [`FEED_COLOURS`] for the others, without those that look like the accent or like a chosen one. With more calendars than colours
/// they start over.
fn feed_colours(chosen: &[Option<u32>], accent: Hsla) -> Vec<Hsla> {
    let alike = |a: Hsla, b: Hsla| {
        let turn = (a.h - b.h).abs();
        a.s > 0.3 && b.s > 0.3 && turn.min(1.0 - turn) < 0.06
    };
    let own = |c: u32| Hsla::from(rgb(c));
    let mut free: Vec<Hsla> = FEED_COLOURS.into_iter().map(own).collect();
    free.retain(|c| !alike(*c, accent) && !chosen.iter().flatten().any(|o| alike(*c, own(*o))));
    let mut next = free.iter().copied().cycle();
    chosen
        .iter()
        .enumerate()
        .map(|(i, c)| match c {
            Some(c) => own(*c),
            None if i == 0 => accent,
            None => next.next().unwrap_or(accent),
        })
        .collect()
}

/// The lines each event of the list gets, of the `room` there is: one each, and what is left goes one by one to those whose text needs
/// more (`needed`), so a long title is shown whole on a day with room for it instead of being cut (issue 3589).
fn share_lines(needed: &[usize], room: usize) -> Vec<usize> {
    let mut lines = vec![1; needed.len()];
    for _ in needed.len()..room {
        let short = lines.iter_mut().zip(needed).filter(|(has, needs)| **has < **needs).min_by_key(|(has, _)| **has);
        match short {
            Some((has, _)) => *has += 1,
            None => break,
        }
    }
    lines
}

/// How many lines a text of the list takes at this width, logical px.
fn lines_of(text: &str, width: f32, window: &Window) -> usize {
    let text: SharedString = text.to_string().into();
    let run = window.text_style().to_run(text.len());
    let shaped = window.text_system().shape_text(text, px(TEXT), &[run], Some(px(width)), None);
    shaped.map_or(1, |lines| lines.iter().map(|l| l.wrap_boundaries().len() + 1).sum::<usize>().max(1))
}

fn dot(colour: Hsla) -> Div {
    div().size(px(DOT)).flex_shrink_0().rounded_full().bg(colour)
}

/// Current Unix epoch seconds.
fn now_epoch_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// Minutes remaining in an active Focus session (rounded up to at least 1 while active; `None` when unset or expired).
pub fn focus_remaining_mins(end_epoch: Option<u64>, now_epoch: u64) -> Option<u32> {
    let end = end_epoch?;
    if end <= now_epoch {
        return None;
    }
    let rem = end - now_epoch;
    Some(((rem + 59) / 60).max(1) as u32)
}

/// The Windows 11 notification card, logical px (measured at 125 % on build 26300): its header, a program's heading, and a
/// notification's line with the time above its texts.
const W11_NOTIF_HEAD_H: f32 = 48.0;
const W11_GROUP_H: f32 = 40.0;
const W11_TIME_H: f32 = 32.0;
const W11_LINE_H: f32 = 20.0;
/// A program's picture in its heading.
const W11_ICON: f32 = 16.0;
/// Maximum number of program pictures kept while the panel is hidden.
const W11_MAX_ICONS: usize = 64;

/// How tall a notification is estimated: the line with its time, its title, and up to two lines of its text.
fn win11_item_height(title: &str, body: &str) -> f32 {
    let lines = if body.is_empty() { 0 } else { (body.lines().map(|l| l.chars().count().div_ceil(48).max(1)).sum::<usize>()).min(2) };
    W11_TIME_H + 12.0 + 16.0 + W11_LINE_H * (usize::from(!title.is_empty()) + lines) as f32
}

/// Windows 11 notifications card height: compact 120 dip when empty, else as tall as its `content` up to `max_h`, then it scrolls.
pub fn win11_notif_height(content: f32, max_h: f32) -> f32 {
    let wanted = if content <= 0.0 { 120.0 } else { 2.0 + W11_NOTIF_HEAD_H + content };
    wanted.clamp(120.0, max_h.max(120.0))
}

/// Windows 11 calendar card height when expanded vs collapsed.
pub fn win11_cal_height(collapsed: bool) -> f32 {
    if collapsed { 52.0 + 44.0 } else { 462.0 }
}

/// The × at the right end of a program's heading or a notification, as tall as its line: seen under the pointer or with the keyboard.
fn win11_x(id: impl Into<ElementId>, h: f32, focus: &FocusHandle, fg: Hsla, hover: Hsla, ring: Hsla) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(40.0))
        .h(px(h))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .opacity(0.0)
        .border_1()
        .border_color(transparent_black())
        .text_color(fg)
        .track_focus(focus)
        .focus_visible(move |s| s.opacity(1.0).border_color(ring))
        .hover(move |s| s.bg(hover))
        .child(crate::icons::windows_theme_glyph("\u{E8BB}", px(10.0)))
}

fn capital(word: &str) -> String {
    let mut c = word.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// Changes the saved Focus session (or another of this panel's settings) as every other setting is changed.
fn save(cx: &mut App, f: impl FnOnce(&mut crate::settings::Settings)) {
    if cx.has_global::<crate::settings::Settings>() {
        crate::settings::update(cx, f);
    }
}

fn saved_focus(cx: &App) -> (Option<u64>, Option<bool>) {
    cx.try_global::<crate::settings::Settings>().map_or((None, None), |s| (s.dock_focus_end_epoch, s.dock_focus_prev_dnd))
}

/// Whether a saved Focus session is over now: its time came, or the Windows 11 Dock that showed it is no longer the one in use.
fn focus_over(end: u64, now: u64, win11: bool) -> bool {
    !win11 || now >= end
}

fn focus_saved_ok(s: rf_settings::merge::Saved) -> bool {
    matches!(s, rf_settings::merge::Saved::Wrote | rf_settings::merge::Saved::Nothing)
}

/// Pure ordered start sequence: read real previous DND state, persist the recovery record to disk, then mute ONLY if saved.
/// An unverified write may have applied, so keep the recovery record for restoration.
pub(crate) fn focus_start_step(
    end_epoch: u64,
    read_prev_dnd: impl FnOnce() -> Option<bool>,
    mut save_record: impl FnMut(Option<u64>, Option<bool>) -> bool,
    set_banners: impl FnOnce(bool) -> SetOutcome,
) -> Option<bool> {
    let prev_dnd = read_prev_dnd()?;
    if !save_record(Some(end_epoch), Some(prev_dnd)) {
        log::warn!("focus: recovery record could not be written; refusing to mute notifications");
        return None;
    }
    match set_banners(false) {
        SetOutcome::Applied => Some(prev_dnd),
        SetOutcome::Unverified => {
            log::warn!("focus: could not verify muted notifications; keeping recovery record");
            None
        }
        SetOutcome::Rejected => {
            log::warn!("focus: muting notifications was rejected; clearing recovery record");
            let _ = save_record(None, None);
            None
        }
    }
}

/// Pure ordered end sequence: restore previous banner state, and clear the recovery record ONLY after confirmed restore.
pub(crate) fn focus_end_step(
    prev_dnd: bool,
    set_banners: impl FnOnce(bool) -> bool,
    clear_record: impl FnOnce(Option<u64>, Option<bool>) -> bool,
) -> bool {
    if !set_banners(!prev_dnd) {
        log::warn!("focus: restoring notifications failed; keeping recovery record for retry");
        return false;
    }
    clear_record(None, None)
}

/// Ends the saved Focus session if there is one, and puts Do not disturb back as it was before it.
/// Runs synchronously on the ordered mute queue (used on permanent stop / handoff); clears the two Focus fields ONLY after
/// confirmed restoration, never touching any other setting in the file.
pub fn end_focus_now(cx: &mut App) {
    let (Some(_), prev) = saved_focus(cx) else { return };
    let prev_dnd = prev.unwrap_or(false);
    let cleared = rf_win::toasts::mute::call(move || {
        focus_end_step(
            prev_dnd,
            rf_win::toasts::mute::set_banners_enabled,
            |e, p| focus_saved_ok(crate::settings::Settings::save_focus_fields(e, p)),
        )
    })
    .unwrap_or(false);
    if cleared && cx.has_global::<crate::settings::Settings>() {
        let s = cx.global_mut::<crate::settings::Settings>();
        s.dock_focus_end_epoch = None;
        s.dock_focus_prev_dnd = None;
    }
}

/// Restores an expired Focus session at startup of Files or the Dock, asynchronously on the ordered mute queue so startup
/// never blocks on COM. Keeps the recovery record if restoration fails so the next start retries.
pub fn restore_focus_if_expired(cx: &mut App) {
    let (Some(end), prev) = saved_focus(cx) else { return };
    if now_epoch_secs() < end {
        return;
    }
    let prev_dnd = prev.unwrap_or(false);
    cx.spawn(async move |cx| {
        let cleared = cx
            .background_executor()
            .spawn(async move {
                rf_win::toasts::mute::call(move || {
                    focus_end_step(
                        prev_dnd,
                        rf_win::toasts::mute::set_banners_enabled,
                        |e, p| focus_saved_ok(crate::settings::Settings::save_focus_fields(e, p)),
                    )
                })
                .unwrap_or(false)
            })
            .await;
        if cleared {
            let _ = cx.update(|cx| {
                if cx.has_global::<crate::settings::Settings>() {
                    let s = cx.global_mut::<crate::settings::Settings>();
                    s.dock_focus_end_epoch = None;
                    s.dock_focus_prev_dnd = None;
                }
            });
        }
    })
    .detach();
}

/// Ends a Focus session when its time comes, whether the clock's panel is open or not: looked at now (it may have run out while no Dock
/// ran) and then every 20 s at most for as long as there is one. Nothing runs without a session.
pub fn watch_focus(cx: &mut App) {
    static WATCHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let Some(end) = saved_focus(cx).0 else { return };
    if focus_over(end, now_epoch_secs(), super::skin::win11()) {
        restore_focus_if_expired(cx);
        return;
    }
    if WATCHING.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    cx.spawn(async move |cx| {
        loop {
            let left = cx.update(|cx| saved_focus(cx).0).map(|end| end.saturating_sub(now_epoch_secs()));
            let Some(left) = left else { break };
            if left == 0 {
                cx.update(restore_focus_if_expired);
                break;
            }
            cx.background_executor().timer(Duration::from_secs(left.min(20))).await;
        }
        WATCHING.store(false, std::sync::atomic::Ordering::Relaxed);
    })
    .detach();
}

/// The panel's height, logical px: the same whatever the month, as the grid always has six rows; a line more for each of Windows'
/// additional clocks that is on (issue 767).
pub fn height() -> f32 {
    if super::skin::win11() {
        return 120.0 + super::skin::FLYOUT_GAP + 462.0;
    }
    let others = clock::other_clocks().len() as f32;
    let agenda = if super::cal_feed::has_feed() { AGENDA_H + GAP } else { 0.0 };
    2.0 * PAD + DATE_H + NAV_H + HEAD_H + 6.0 * CELL_H + TIME_H + LINK_H + 4.0 * GAP + others * OTHER_H + agenda
}

pub fn size() -> (f32, f32) {
    (if super::skin::win11() { super::skin::CALENDAR_W } else { WIDTH }, height())
}

/// The language of the names.
fn calendar_lang(lang: crate::i18n::Lang) -> CalendarLocale {
    match lang {
        crate::i18n::Lang::System => CalendarLocale::System,
        crate::i18n::Lang::Tr => CalendarLocale::Turkish,
        crate::i18n::Lang::En => CalendarLocale::English,
        tag @ crate::i18n::Lang::Other(_) => CalendarLocale::Named(tag.code()),
    }
}

/// The chosen day and today: what the keys and the buttons change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalModel {
    pub chosen: Date,
    pub today: Date,
}

impl CalModel {
    pub fn new(today: Date) -> CalModel {
        CalModel { chosen: today, today }
    }

    /// A key of the grid.
    pub fn key(&mut self, key: Key) {
        self.chosen = calendar::key_target(self.chosen, key, self.today);
    }

    /// The month before (-1) or after (+1) the chosen day's.
    pub fn step_month(&mut self, n: i32) {
        self.chosen = self.chosen.add_months(n);
    }

    /// Whether the month button can go that way (the panel's years end at January 1900 and December 2100).
    pub fn can_step(&self, n: i32) -> bool {
        self.chosen.add_months(n).year != self.chosen.year || self.chosen.add_months(n).month != self.chosen.month
    }

    pub fn go_today(&mut self) {
        self.chosen = self.today;
    }

    pub fn pick(&mut self, d: Date) {
        self.chosen = d.clamped();
    }

    /// The date changed under the open panel (midnight): a panel that was showing today keeps showing today.
    pub fn new_day(&mut self, today: Date) {
        if self.chosen == self.today {
            self.chosen = today;
        }
        self.today = today;
    }

    pub fn grid(&self, first_dow: u8) -> Grid {
        calendar::month_grid(self.chosen.year, self.chosen.month, first_dow, Some(self.today))
    }
}

/// Milliseconds to the next full second (at least 1, so a timer set from it never shows the old second).
pub fn ms_to_next_second(millisecond: u16) -> u64 {
    (1000 - u64::from(millisecond.min(999))).max(1)
}

pub struct CalView {
    hwnd: isize,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    /// On the screen or easing out (false while hidden: nothing is built then).
    shown: bool,
    closing: bool,
    anim: Option<(Instant, bool)>,
    focus: FocusHandle,
    stops: RefCell<HashMap<(&'static str, usize), FocusHandle>>,
    model: CalModel,
    first_dow: u8,
    labels: calendar::LocalizedLabels,
    /// The user's time pattern with seconds, and the AM / PM words, read when the panel opens.
    pattern: String,
    am: String,
    pm: String,
    /// Windows' enabled additional clocks, read once when the panel opens rather than on every render frame.
    other_clocks: Vec<clock::OtherClock>,
    /// The seconds' ticker; it exists only while the panel is open.
    _tick: Option<Task<()>>,
    /// The day under the pointer (cell index in the grid). The hover look comes from this state and a repaint at once: a style-only
    /// hover waited for the next tick of the seconds (up to a second or two) before it showed.
    hot_day: Option<usize>,
    /// Windows 11 look: whether the month grid is collapsed by the header chevron (persisted in Settings).
    collapsed: bool,
    /// Windows 11 look: Focus timer duration in minutes (5..=120).
    focus_mins: u32,
    /// Windows 11 look: active Focus session end timestamp and prior DND state.
    focus_end_epoch: Option<u64>,
    focus_prev_dnd: Option<bool>,
    /// Windows 11 look: real notifications stream inside the upper card.
    notif_live: Option<Watch>,
    notif_tasks: Vec<Task<()>>,
    notif_snapshot: Option<Snapshot>,
    notif_groups: Vec<Group>,
    notif_muted: bool,
    notif_mute_busy: bool,
    notif_mute_gen: u64,
    notif_reported_h: f32,
    notif_icons: IconCache,
    /// The user's short time and date patterns, for when a notification came.
    short_time: String,
    date_pattern: String,
}

impl CalView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        CalView {
            hwnd: crate::look::window::hwnd_of(window),
            popup: None,
            _watch: None,
            shown: false,
            closing: false,
            anim: None,
            focus: cx.focus_handle(),
            hot_day: None,
            collapsed: false,
            focus_mins: 30,
            focus_end_epoch: None,
            focus_prev_dnd: None,
            notif_live: None,
            notif_tasks: Vec::new(),
            notif_snapshot: None,
            notif_groups: Vec::new(),
            notif_muted: false,
            notif_mute_busy: false,
            notif_mute_gen: 0,
            notif_reported_h: 0.0,
            notif_icons: IconCache::default(),
            short_time: "HH:mm".into(),
            date_pattern: "dd.MM.yyyy".into(),
            stops: RefCell::new(HashMap::new()),
            model: CalModel::new(calendar::today()),
            first_dow: 0,
            labels: calendar::LocalizedLabels::default(),
            pattern: "HH:mm:ss".into(),
            am: "AM".into(),
            pm: "PM".into(),
            other_clocks: Vec::new(),
            _tick: None,
        }
    }

    fn stop(&self, key: &'static str, i: usize, cx: &mut Context<Self>) -> FocusHandle {
        self.stops.borrow_mut().entry((key, i)).or_insert_with(|| cx.focus_handle().tab_stop(true)).clone()
    }

    // ------------------------------------------------------------------ opening and closing (called by panel.rs)

    /// About to be shown: today, the user's week and time pattern, and the ticker for the seconds.
    pub fn on_open(&mut self, _dark: bool, _window: &mut Window, cx: &mut Context<Self>) {
        self.shown = true;
        self.closing = false;
        self.anim = Some((Instant::now(), true));
        self.model = CalModel::new(calendar::today());
        self.first_dow = calendar::first_day_of_week();
        self.labels = calendar::LocalizedLabels::default();
        self.pattern = calendar::long_time_pattern();
        let f = clock::system_formats();
        (self.am, self.pm, self.short_time, self.date_pattern) = (f.am, f.pm, f.time, f.date);
        self.other_clocks = clock::other_clocks();
        if let Some(s) = cx.try_global::<crate::settings::Settings>() {
            self.collapsed = s.dock_win11_calendar_collapsed;
            self.focus_end_epoch = s.dock_focus_end_epoch;
            self.focus_prev_dnd = s.dock_focus_prev_dnd;
        }
        // If a persisted Focus session already expired while closed, end it and restore DND right away.
        if focus_remaining_mins(self.focus_end_epoch, now_epoch_secs()).is_none() && self.focus_end_epoch.is_some() {
            self.end_focus_session(cx);
        }
        if super::skin::win11() {
            self.start_win11_notifs(cx);
        }
        self.start_ticker(cx);
        cx.notify();
    }

    /// The button was pressed again while the panel was shrinking back into its island (`grow_host.rs`): the motion turns round and the
    /// panel is open again as it was (the month the user turned to stays).
    pub fn on_reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = true;
        self.closing = false;
        self.anim = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn on_shown(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.popup.is_none() && self.shown {
            // an island growing into this panel: its glass is a shape in the window that the growth moves (grow_host.rs)
            self.popup = Some(match super::grow_host::shape_for_attach(super::panel::CALENDAR, cx) {
                Some((shape, radius)) => PopupGlass::start_dock_panel_shaped(self.hwnd, dark, shape, radius),
                None => PopupGlass::start_dock_panel(self.hwnd, dark),
            });
            self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn on_close(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.closing = true;
        self.anim = Some((Instant::now(), false));
        cx.notify();
    }

    /// Hidden: the glass comes off, the ticker ends, and notification texts are dropped.
    pub fn on_hidden(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.shown = false;
        self.anim = None;
        self.popup = None;
        self._watch = None;
        self._tick = None;
        self.hot_day = None;
        if self.notif_live.is_some() || !self.notif_tasks.is_empty() || self.notif_snapshot.is_some() {
            let evicted = self.notif_icons.prune_returning(W11_MAX_ICONS, |_| true);
            super::tray_strip::retire(evicted, cx);
            self.notif_live = None;
            self.notif_tasks.clear();
            self.notif_snapshot = None;
            self.notif_groups.clear();
            self.notif_mute_busy = false;
            self.notif_mute_gen = self.notif_mute_gen.wrapping_add(1);
            notif_state::panel_open(false, cx);
        }
        cx.notify();
    }

    fn max_win11_notif_h(&self, cx: &App) -> f32 {
        // the room above the bar, as the panel is placed in it (`panel::placed`), less the 8 px Windows leaves at the screen's top
        let room = super::host::monitor_work(cx).map_or(816.0, |(scale, work)| {
            let bar = super::host::visible_glass_rect(super::host::Kind::Right, cx).map_or(work.bottom, |g| g.top);
            (bar - work.top) as f32 / scale.max(1.0)
        });
        (room - super::skin::FLYOUT_GAP - win11_cal_height(self.collapsed) - super::skin::FLYOUT_GAP - 8.0).max(120.0)
    }

    /// The height of everything in the notification list, 0 while there is nothing.
    fn notif_content_h(&self) -> f32 {
        let Some(snap) = &self.notif_snapshot else { return 0.0 };
        let items: f32 = snap.toasts.iter().map(|t| win11_item_height(&t.title, &toasts::body_lines(&t.body)) + 1.0).sum();
        items + self.notif_groups.len() as f32 * W11_GROUP_H
    }

    /// The pictures of the programs in the list, in its order; one that has not come yet is asked for.
    fn group_pictures(&mut self, cx: &mut Context<Self>) -> Vec<Option<std::sync::Arc<RenderImage>>> {
        let scale = cx.try_global::<super::look::Env>().map_or(1.0, |e| e.scale);
        let px_size = (W11_ICON * scale.max(1.0)).ceil() as u32;
        let ids: Vec<String> = self.notif_groups.iter().map(|g| g.app_id.clone()).collect();
        ids.into_iter()
            .map(|id| {
                if id.is_empty() {
                    return None;
                }
                let key = super::notif_view::icon_key(&id, px_size);
                let img = self.notif_icons.get(&key);
                if img.is_none() && self.notif_icons.start_loading(&key, Instant::now()) {
                    cx.spawn(async move |this, cx| {
                        let srcs = vec![rf_win::dock::IconSource::Packaged(id)];
                        let bgra = cx.background_executor().spawn(async move { icons::load_bgra(&srcs, px_size) }).await;
                        let _ = this.update(cx, |me, cx| {
                            me.notif_icons.finish(&key, bgra.and_then(icons::to_image), Instant::now());
                            cx.notify();
                        });
                    })
                    .detach();
                }
                img
            })
            .collect()
    }

    /// When a notification came, as Windows 11 writes it: the time today, "Yesterday", or the date.
    fn notif_when(&self, created: i64, now: i64, today: i64) -> String {
        let clock_text = |pattern: &str| toasts::local_clock(created).map(|t| clock::format_pattern(pattern, &t, &self.am, &self.pm)).unwrap_or_default();
        if created <= 0 {
            return String::new();
        }
        let day = toasts::local_day(created);
        if created > now || day == today {
            clock_text(&self.short_time)
        } else if today - day == 1 {
            capital(t!("dün"))
        } else {
            clock_text(&self.date_pattern)
        }
    }

    fn win11_panel_height(&self, cx: &App) -> f32 {
        let notif_h = win11_notif_height(self.notif_content_h(), self.max_win11_notif_h(cx));
        notif_h + super::skin::FLYOUT_GAP + win11_cal_height(self.collapsed)
    }

    fn refit_win11(&mut self, cx: &mut Context<Self>) {
        if !self.shown || !super::skin::win11() {
            return;
        }
        let h = self.win11_panel_height(cx);
        if (h - self.notif_reported_h).abs() > 0.5 {
            self.notif_reported_h = h;
            super::panel::relayout_sized(super::panel::CALENDAR, (super::skin::CALENDAR_W, h), cx);
        }
    }

    fn start_win11_notifs(&mut self, cx: &mut Context<Self>) {
        self.notif_snapshot = None;
        self.notif_groups.clear();
        self.notif_mute_busy = false;
        self.notif_mute_gen = self.notif_mute_gen.wrapping_add(1);
        let mute_gen = self.notif_mute_gen;
        cx.spawn(async move |this, cx| {
            let muted = cx.background_executor().spawn(async { !rf_win::toasts::mute::banners_enabled() }).await;
            let _ = this.update(cx, |me, cx| {
                if me.shown && me.notif_mute_gen == mute_gen && !me.notif_mute_busy {
                    me.notif_muted = muted;
                    cx.notify();
                }
            });
        })
        .detach();
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<Snapshot>();
        self.notif_live = Some(listener::watch(toasts::POLL_EVERY, move |s| {
            let _ = tx.unbounded_send(s.clone());
        }));
        let task = cx.spawn(async move |this, cx| {
            while let Some(snap) = rx.next().await {
                if this.update(cx, |me, cx| me.apply_notif_snapshot(snap, cx)).is_err() {
                    break;
                }
            }
        });
        self.notif_tasks = vec![task];
        self.notif_reported_h = self.win11_panel_height(cx);
        notif_state::panel_open(true, cx);
    }

    fn apply_notif_snapshot(&mut self, snap: Snapshot, cx: &mut Context<Self>) {
        if !self.shown {
            return;
        }
        let same = self.notif_snapshot.as_ref().is_some_and(|old| {
            old.access == snap.access
                && old.remove_refused == snap.remove_refused
                && toasts::diff(&old.toasts, &snap.toasts).is_empty()
        });
        if same {
            return;
        }
        let groups = toasts::group(&snap.toasts);
        notif_state::told_by_panel(snap.access, snap.toasts.len(), cx);
        self.notif_groups = groups;
        self.notif_snapshot = Some(snap);
        self.refit_win11(cx);
        cx.notify();
    }

    fn toggle_dnd(&mut self, cx: &mut Context<Self>) {
        if !self.live() || self.notif_mute_busy {
            return;
        }
        self.notif_mute_busy = true;
        self.notif_mute_gen = self.notif_mute_gen.wrapping_add(1);
        let mute_gen = self.notif_mute_gen;
        let enable_banners = self.notif_muted;
        cx.spawn(async move |this, cx| {
            let muted = cx
                .background_executor()
                .spawn(async move {
                    let ok = rf_win::toasts::mute::set_banners_enabled(enable_banners);
                    if ok { !enable_banners } else { !rf_win::toasts::mute::banners_enabled() }
                })
                .await;
            let _ = this.update(cx, |me, cx| {
                if me.notif_mute_gen == mute_gen {
                    me.notif_mute_busy = false;
                    me.notif_muted = muted;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn clear_all_notifs(&mut self, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        if let Some(live) = &self.notif_live {
            live.clear();
        }
        cx.notify();
    }

    fn dismiss_notif(&mut self, id: u32, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        if let Some(live) = &self.notif_live {
            live.remove(id);
        }
        cx.notify();
    }

    fn dismiss_group(&mut self, ids: &[u32], cx: &mut Context<Self>) {
        for &id in ids {
            self.dismiss_notif(id, cx);
        }
    }

    fn open_notif_app(&mut self, id: u32, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        let Some(t) = self.notif_snapshot.as_ref().and_then(|s| s.toasts.iter().find(|t| t.id == id)) else { return };
        if t.app_id.trim().is_empty() {
            return;
        }
        let app = AppEntry { name: t.app.clone(), id: t.app_id.clone() };
        self.closing = true;
        cx.background_executor()
            .spawn(async move {
                let groups = rf_win::dock::identity::running_groups();
                if let Some(hwnd) = super::notif_view::window_of(&groups, &app.id) {
                    rf_win::dock::launch::activate(hwnd);
                } else if let Err(e) = startapps::launch(&app) {
                    log::debug!("calendar notifications: could not open app: {e:#}");
                }
            })
            .detach();
        cx.defer(|cx| super::panel::close(CloseCause::Chosen, cx));
    }

    fn toggle_focus_session(&mut self, cx: &mut Context<Self>) {
        if focus_remaining_mins(self.focus_end_epoch, now_epoch_secs()).is_some() {
            self.end_focus_session(cx);
        } else {
            self.start_focus_session(cx);
        }
    }

    fn start_focus_session(&mut self, cx: &mut Context<Self>) {
        let mins = self.focus_mins.clamp(5, 120);
        let end_epoch = now_epoch_secs() + u64::from(mins) * 60;
        self.notif_mute_gen = self.notif_mute_gen.wrapping_add(1);
        let mute_gen = self.notif_mute_gen;
        cx.spawn(async move |this, cx| {
            // Ordered on the single mute queue: read real previous state, persist recovery record (ONLY its two fields), THEN mute.
            let prev = cx
                .background_executor()
                .spawn(async move {
                    rf_win::toasts::mute::call(move || {
                        focus_start_step(
                            end_epoch,
                            || rf_win::toasts::mute::banners_enabled_checked().map(|on| !on),
                            |e, p| focus_saved_ok(crate::settings::Settings::save_focus_fields(e, p)),
                            rf_win::toasts::mute::set_banners_enabled_outcome,
                        )
                    })
                    .flatten()
                })
                .await;
            let _ = this.update(cx, |me, cx| {
                if let Some(prev_dnd) = prev {
                    me.focus_end_epoch = Some(end_epoch);
                    me.focus_prev_dnd = Some(prev_dnd);
                    if cx.has_global::<crate::settings::Settings>() {
                        let s = cx.global_mut::<crate::settings::Settings>();
                        s.dock_focus_end_epoch = Some(end_epoch);
                        s.dock_focus_prev_dnd = Some(prev_dnd);
                    }
                    if me.notif_mute_gen == mute_gen {
                        me.notif_muted = true;
                    }
                    watch_focus(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn end_focus_session(&mut self, cx: &mut Context<Self>) {
        let Some(prev_dnd) = self.focus_prev_dnd.or_else(|| saved_focus(cx).1) else {
            self.focus_end_epoch = None;
            return;
        };
        self.notif_mute_gen = self.notif_mute_gen.wrapping_add(1);
        let mute_gen = self.notif_mute_gen;
        cx.spawn(async move |this, cx| {
            // Ordered on the single mute queue: restore banners FIRST, clear the recovery record ONLY after confirmed restore.
            let cleared = cx
                .background_executor()
                .spawn(async move {
                    rf_win::toasts::mute::call(move || {
                        focus_end_step(
                            prev_dnd,
                            rf_win::toasts::mute::set_banners_enabled,
                            |e, p| focus_saved_ok(crate::settings::Settings::save_focus_fields(e, p)),
                        )
                    })
                    .unwrap_or(false)
                })
                .await;
            let _ = this.update(cx, |me, cx| {
                if cleared {
                    me.focus_end_epoch = None;
                    me.focus_prev_dnd = None;
                    if cx.has_global::<crate::settings::Settings>() {
                        let s = cx.global_mut::<crate::settings::Settings>();
                        s.dock_focus_end_epoch = None;
                        s.dock_focus_prev_dnd = None;
                    }
                    if me.notif_mute_gen == mute_gen {
                        me.notif_muted = prev_dnd;
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn set_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        self.collapsed = collapsed;
        save(cx, move |s| s.dock_win11_calendar_collapsed = collapsed);
        self.refit_win11(cx);
        cx.notify();
    }

    /// One task that wakes at each second while the panel is open, and ends when it is not.
    fn start_ticker(&mut self, cx: &mut Context<Self>) {
        self._tick = Some(cx.spawn(async move |this, cx| {
            loop {
                let wait = ms_to_next_second(clock::local_time().millisecond) + 5;
                cx.background_executor().timer(Duration::from_millis(wait)).await;
                let alive = this.update(cx, |me, cx| {
                    if !me.shown {
                        return false;
                    }
                    me.model.new_day(calendar::today());
                    if me.focus_end_epoch.is_some()
                        && focus_remaining_mins(me.focus_end_epoch, now_epoch_secs()).is_none()
                    {
                        me.end_focus_session(cx);
                    }
                    cx.notify();
                    true
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        }));
    }

    // ------------------------------------------------------------------ doing things (each is the user's own click or key)

    fn live(&self) -> bool {
        self.shown && !self.closing
    }

    fn open_settings(&mut self, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        self.closing = true;
        panel_parts::open_uri("ms-settings:dateandtime");
        cx.defer(|cx| super::panel::close(CloseCause::Chosen, cx));
    }

    fn time_text(&self) -> String {
        clock::format_pattern(&self.pattern, &clock::local_time(), &self.am, &self.pm)
    }

    /// Windows' additional clocks, a line each: the clock's name, and its time without the seconds (and the day, when it is another
    /// day there).
    fn render_others(&self, look: &Look) -> Vec<AnyElement> {
        if self.other_clocks.is_empty() {
            return Vec::new();
        }
        let today = clock::local_time();
        let short = self.pattern.replace(":ss", "").replace(".ss", "");
        self.other_clocks
            .iter()
            .filter_map(|c| {
                let t = c.now()?;
                let mut when = clock::format_pattern(&short, &t, &self.am, &self.pm);
                if (t.year, t.month, t.day) != (today.year, today.month, today.day) {
                    when = format!("{when}  {:02}.{:02}", t.day, t.month);
                }
                Some(
                    h_flex()
                        .h(px(OTHER_H))
                        .flex_shrink_0()
                        .justify_between()
                        .items_center()
                        .px_2()
                        .child(div().text_color(look.pal.text_secondary().hsla()).truncate().child(c.name.clone()))
                        .child(div().child(when))
                        .into_any_element(),
                )
            })
            .collect()
    }

    // ------------------------------------------------------------------ drawing the parts

    fn render_nav(&self, look: &Look, labels: &calendar::LocalizedLabels, cx: &mut Context<Self>) -> AnyElement {
        let (prev_ok, next_ok) = (self.model.can_step(-1), self.model.can_step(1));
        let (prev_focus, title_focus, next_focus) = (self.stop("cal-prev", 0, cx), self.stop("cal-title", 0, cx), self.stop("cal-next", 0, cx));
        let (hover, pressed, ring) = (look.pal.hover_fill().hsla(), look.pal.pressed_fill().hsla(), look.pal.ring());
        let title = div()
            .id("cal-title")
            .flex_1()
            .min_w_0()
            .h(px(NAV_H - 4.0))
            .px(px(8.))
            .flex()
            .items_center()
            .rounded(px(8.))
            .border_2()
            .border_color(transparent_black())
            .cursor_pointer()
            .text_size(px(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .track_focus(&title_focus)
            .focus_visible(move |s| s.border_color(ring))
            .hover(move |s| s.bg(hover))
            .active(move |s| s.bg(pressed))
            .tooltip(move |_, cx| rf_ui::tooltip::label(t!("Bugüne dön"), cx))
            .child(labels.month_title().to_owned())
            .on_click(cx.listener(|this, _, _, cx| {
                this.model.go_today();
                cx.notify();
            }));
        h_flex()
            .h(px(NAV_H))
            .flex_shrink_0()
            .items_center()
            .gap(px(4.))
            .child(title)
            .child(
                panel_parts::round_button("cal-prev", L::ChevronLeft, 32.0, look, Some(&prev_focus), Some(t!("Önceki ay")), prev_ok).on_click(cx.listener(|this, _, _, cx| {
                    this.model.step_month(-1);
                    cx.notify();
                })),
            )
            .child(
                panel_parts::round_button("cal-next", L::ChevronRight, 32.0, look, Some(&next_focus), Some(t!("Sonraki ay")), next_ok).on_click(cx.listener(|this, _, _, cx| {
                    this.model.step_month(1);
                    cx.notify();
                })),
            )
            .into_any_element()
    }

    /// The month's line as Windows 11 draws it: the name on the left, two solid arrows on the right.
    fn render_nav11(&self, look: &Look, labels: &calendar::LocalizedLabels, line: Hsla, cx: &mut Context<Self>) -> AnyElement {
        let (hover, pressed, ring) = (look.pal.hover_fill().hsla(), look.pal.pressed_fill().hsla(), look.pal.ring());
        let secondary = look.pal.text_secondary().hsla();
        let button = |id: &'static str, focus: FocusHandle| {
            div()
                .id(id)
                .h(px(37.6))
                .flex()
                .items_center()
                .rounded(px(4.0))
                .border_1()
                .border_color(transparent_black())
                .cursor_pointer()
                .track_focus(&focus)
                .focus_visible(move |s| s.border_color(ring))
                .hover(move |s| s.bg(hover))
                .active(move |s| s.bg(pressed))
        };
        let step = |id: &'static str, glyph: &'static str, tip: &'static str, by: i32, cx: &mut Context<Self>| {
            let on = self.model.can_step(by);
            button(id, self.stop(id, 0, cx))
                .w(px(35.2))
                .ml(px(6.4))
                .justify_center()
                .text_color(if on { secondary } else { secondary.opacity(0.4) })
                .tooltip(move |_, cx| rf_ui::tooltip::label(tip, cx))
                .child(crate::icons::windows_theme_glyph(glyph, px(8.0)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.model.step_month(by);
                    cx.notify();
                }))
        };
        h_flex()
            .flex_shrink_0()
            .border_t_1()
            .border_color(line)
            .pt(px(10.4))
            .pl(px(7.0))
            .child(
                button("cal-title", self.stop("cal-title", 0, cx))
                    .w(px(236.8))
                    .pl(px(11.0))
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .tooltip(move |_, cx| rf_ui::tooltip::label(t!("Bugüne dön"), cx))
                    .child(labels.month_title().to_owned())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.model.go_today();
                        cx.notify();
                    })),
            )
            .child(step("cal-prev", "\u{EDDB}", t!("Önceki ay"), -1, cx))
            .child(step("cal-next", "\u{EDDC}", t!("Sonraki ay"), 1, cx))
            .into_any_element()
    }

    fn render_grid(&self, look: &Look, labels: &calendar::LocalizedLabels, cx: &mut Context<Self>) -> AnyElement {
        let secondary = look.pal.text_secondary().hsla();
        let hover = look.pal.hover_fill().hsla();
        let win11 = super::skin::win11();
        // Windows 11: 40.8 px days, 6.4 apart across and 1.6 down, under a 56.8 px line with the weekdays (measured at 125 %)
        let (head_h, cell_h, day) = if win11 { (56.8, 42.4, 40.8) } else { (HEAD_H, CELL_H, CELL_H - 4.0) };
        let mut heads = h_flex().w_full().h(px(head_h)).flex_shrink_0().when(win11, |d| d.pt(px(5.6)));
        let show_weeks = cx.global::<crate::settings::Settings>().dock_calendar_weeks;
        // A fixed gutter leaves the seven day columns aligned and their keyboard and hover indices unchanged.
        let week_label = |text: String| {
            div().w(px(WEEK_W)).flex_shrink_0().flex().items_center().justify_center()
                .text_size(px(11.)).text_color(secondary).font_weight(FontWeight::SEMIBOLD).child(text)
        };
        if show_weeks {
            heads = heads.child(week_label("ISO".to_owned()));
        }
        for wd in calendar::column_weekdays(self.first_dow) {
            heads = heads.child(
                div().flex_1().min_w_0().flex().items_center().justify_center().text_xs().map(|d| if win11 { d.font_weight(FontWeight::SEMIBOLD) } else { d.text_color(secondary) }).child(labels.day_short(wd).to_owned()),
            );
        }
        // (the first day stands 6.4 px from the card's edge, and half the gap is in its column)
        let mut rows = v_flex().w_full().flex_shrink_0().when(win11, |d| d.px(px(2.2))).child(heads);
        let grid = self.model.grid(self.first_dow);
        // the days of the grid that have an event: a dot under the number for each calendar
        let marked = match (grid.first().and_then(|r| r.first()), grid.last().and_then(|r| r.last())) {
            (Some(a), Some(b)) if super::cal_feed::has_feed() => marks(&super::cal_feed::events(a.date, b.date)),
            _ => Default::default(),
        };
        let several = super::cal_feed::several();
        let colours = feed_colours(&super::cal_feed::colours(), look.accent);
        for (r, row) in grid.iter().enumerate() {
            let mut line = h_flex().w_full().h(px(cell_h)).flex_shrink_0();
            if show_weeks {
                line = line.child(week_label(format!("{:02}", calendar::row_iso_week(row))));
            }
            for (c, cell) in row.iter().enumerate() {
                let date = cell.date;
                let chosen = date == self.model.chosen && !cell.today;
                let (text, fill) = if cell.today {
                    (look.on_accent, Some(look.accent))
                } else if cell.in_month {
                    (look.pal.text().hsla(), None)
                } else {
                    (secondary.opacity(0.55), None)
                };
                let ring = look.pal.ring();
                let idx = r * 7 + c;
                let is_hot = self.hot_day == Some(idx);
                line = line.child(
                    div()
                        .id(("cal-day", r * 7 + c))
                        .flex_1()
                        .min_w_0()
                        .h(px(cell_h))
                        .flex()
                        .map(|d| if win11 { d.items_start() } else { d.items_center() })
                        .justify_center()
                        .cursor_pointer()
                        .child(
                            div()
                                .size(px(day))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .border_2()
                                .border_color(if chosen { ring } else { transparent_black() })
                                .text_size(px(if win11 { 14. } else { 13. }))
                                .text_color(text)
                                .when_some(fill, |d, f| d.bg(f).font_weight(FontWeight::SEMIBOLD))
                                .when(is_hot && fill.is_none(), move |d| d.bg(hover))
                                .when(is_hot && !win11, |d| d.shadow_md())
                                .relative()
                                .child(date.day.to_string())
                                .when_some(marked.get(&date), |d, feeds| {
                                    // on today's accent fill the colours could not be told from it: they stand on a small plate there
                                    let plate = cell.today && several;
                                    let dots = feeds.iter().take(MAX_DOTS).map(|f| {
                                        dot(if cell.today && !several { look.on_accent } else { colours.get(*f).copied().unwrap_or(look.accent) })
                                    });
                                    let dots = h_flex().gap(px(2.)).children(dots).when(plate, |d| d.p(px(1.)).rounded_full().bg(look.on_accent));
                                    d.child(h_flex().absolute().bottom(px(if plate { 2. } else { 3. })).left_0().right_0().justify_center().child(dots))
                                }),
                        )
                        .on_hover(cx.listener(move |this, on: &bool, _, cx| {
                            let next = if *on { Some(idx) } else if this.hot_day == Some(idx) { None } else { this.hot_day };
                            if this.hot_day != next {
                                this.hot_day = next;
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.model.pick(date);
                            cx.notify();
                        })),
                );
            }
            rows = rows.child(line);
        }
        rows.into_any_element()
    }

    /// The chosen day's events (only with a calendar's address): its calendar's dot (with several addresses), "Tüm gün" or the time,
    /// the title, the place in grey.
    fn render_agenda(&self, look: &Look, window: &Window) -> Option<AnyElement> {
        if !super::cal_feed::has_feed() {
            return None;
        }
        let secondary = look.pal.text_secondary().hsla();
        let day = super::cal_feed::events(self.model.chosen, self.model.chosen);
        let mut col = v_flex().h(px(AGENDA_H)).flex_shrink_0().overflow_hidden();
        if day.is_empty() {
            col = col.child(div().h(px(AGENDA_LINE_H)).flex().items_center().text_color(secondary).child(t!("Etkinlik yok")));
        }
        let several = super::cal_feed::several();
        let colours = feed_colours(&super::cal_feed::colours(), look.accent);
        let needed: Vec<usize> = day
            .iter()
            .take(AGENDA_LINES)
            .map(|d| {
                let place = if d.event.location.is_empty() { 0.0 } else { PLACE_W + GAP };
                let title = WIDTH - 2.0 * PAD - WHEN_W - GAP - place - if several { DOT + GAP } else { 0.0 };
                let place_lines = if d.event.location.is_empty() { 1 } else { lines_of(&d.event.location, PLACE_W, window) };
                lines_of(&d.event.summary, title, window).max(place_lines)
            })
            .collect();
        // (the last line says how many more there are, when there are more)
        let room = if day.len() > AGENDA_LINES { AGENDA_LINES } else { AGENDA_LINES + 1 };
        for (FeedDay { feeds, event: o }, lines) in day.iter().zip(share_lines(&needed, room)) {
            let when = o.time.map_or_else(|| t!("Tüm gün").to_string(), |t| t.format("%H:%M").to_string());
            col = col.child(
                h_flex()
                    .items_start()
                    .flex_shrink_0()
                    .max_h(px(lines as f32 * AGENDA_LINE_H))
                    .overflow_hidden()
                    .line_height(px(AGENDA_LINE_H))
                    .gap_2()
                    .min_w_0()
                    .when(several, |d| {
                        // one under the other, so that the times stay in one column
                        let dots = feeds.iter().take(MAX_DOTS).map(|f| dot(colours.get(*f).copied().unwrap_or(look.accent)));
                        d.child(v_flex().h(px(AGENDA_LINE_H)).flex_shrink_0().justify_center().gap(px(2.)).children(dots))
                    })
                    .child(div().w(px(WHEN_W)).flex_shrink_0().text_color(secondary).child(when))
                    .child(div().flex_1().min_w_0().line_clamp(lines).text_ellipsis().child(o.summary.clone()))
                    .when(!o.location.is_empty(), |d| {
                        d.child(div().max_w(px(PLACE_W)).flex_shrink_0().line_clamp(lines).text_ellipsis().text_color(secondary).child(o.location.clone()))
                    }),
            );
        }
        if day.len() > AGENDA_LINES {
            col = col.child(div().h(px(AGENDA_LINE_H)).flex().items_center().text_color(secondary).child(t!("+{n} daha").replace("{n}", &(day.len() - AGENDA_LINES).to_string())));
        }
        Some(col.into_any_element())
    }

    fn render_link(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let focus = self.stop("cal-settings", 0, cx);
        let (hover, pressed, ring) = (look.pal.hover_fill().hsla(), look.pal.pressed_fill().hsla(), look.pal.ring());
        let secondary = look.pal.text_secondary().hsla();
        h_flex()
            .id("cal-settings")
            .h(px(LINK_H))
            .flex_shrink_0()
            .px(px(10.))
            .gap(px(8.))
            .items_center()
            .rounded(px(10.))
            .border_2()
            .border_color(transparent_black())
            .bg(look.pal.field_fill().hsla())
            .cursor_pointer()
            .text_sm()
            .track_focus(&focus)
            .focus_visible(move |s| s.border_color(ring))
            .hover(move |s| s.bg(hover))
            .active(move |s| s.bg(pressed))
            .child(div().flex_1().min_w_0().truncate().child(t!("Tarih ve saat ayarları")))
            .child(Icon::new(L::ExternalLink).size(icon::SM).text_color(secondary))
            .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx)))
            .into_any_element()
    }
}

impl Render for CalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // hidden: nothing to build
        if !self.shown {
            return div().size_full().into_any_element();
        }
        let pal = super::panel::palette(cx);
        let look = Look::of(pal);
        let lang = calendar_lang(cx.global::<crate::settings::Settings>().language);
        self.labels.update(lang, self.model.chosen.year, self.model.chosen.month, self.model.today);
        let pictures = if super::skin::win11() { self.group_pictures(cx) } else { Vec::new() };
        let labels = &self.labels;
        // The island's glass is growing into this panel (`grow_host.rs`): the motion decides what is seen, the 120 ms easing stays out of it.
        let grown = super::grow_host::view_frame(super::panel::CALENDAR, cx);
        let win11 = super::skin::win11();
        let fill = if win11 {
            let fb = grown.map_or_else(|| self.popup.as_ref().is_none_or(|g| g.fallback()), |g| g.plain);
            super::skin::panel_fill_win11(look.dark, fb).hsla()
        } else {
            glass_watch::dock_panel_fill(look.dark, grown.map_or_else(|| self.popup.as_ref().is_none_or(|g| g.fallback()), |g| g.plain))
        };
        let frame = match (self.anim, grown) {
            (_, Some(_)) | (None, None) => geo::Frame { opacity: 1.0, drop_px: 0.0, done: true },
            (Some((t, opening)), None) if super::skin::win11() => super::skin::flyout_frame(t.elapsed().as_millis() as u32, opening, crate::settings::animations()),
            (Some((t, opening)), None) => geo::frame(t.elapsed().as_millis() as u32, opening, crate::settings::animations()),
        };
        if !frame.done || grown.is_some_and(|g| g.moving) {
            window.request_animation_frame();
        }
        if win11 {
            // B-FIX E / B-FIX3 items 2, 3, 4: TWO separate floating cards 12 dip apart:
            // Upper card: real grouped notifications (DND toggle, Clear all, click to open, × to dismiss, grows up to free height then scrolls).
            // Lower card: calendar (462 dip open / 96 dip collapsed, persisted in Settings) + working Focus session row.
            // Empty space above the cards has no background, no occlude, and no click handler.
            let border = super::skin::flyout_border(look.dark).hsla();
            let secondary = look.pal.text_secondary().hsla();
            let ring = look.pal.ring();
            let hover_bg = look.pal.hover_fill().hsla();
            let card_bg_subtle = if look.dark { hsla(0.0, 0.0, 1.0, 0.06) } else { hsla(0.0, 0.0, 0.0, 0.04) };
            let active_neutral = if look.dark { hsla(0.0, 0.0, 1.0, 0.14) } else { hsla(0.0, 0.0, 0.0, 0.10) };
            let items_count = self.notif_snapshot.as_ref().map_or(0, |s| s.toasts.len());
            let can_remove = self.notif_snapshot.as_ref().is_some_and(Snapshot::removal_offered);
            let max_notif_h = self.max_win11_notif_h(cx);
            let notif_h = win11_notif_height(self.notif_content_h(), max_notif_h);

            let notif_content: AnyElement = match &self.notif_snapshot {
                Some(snap) if !snap.toasts.is_empty() => {
                    let mut list = v_flex().id("cal-notif-scroll").flex_1().min_h_0().overflow_y_scroll();
                    let now = toasts::now_unix();
                    let today = toasts::local_day(now);
                    for (gi, g) in self.notif_groups.iter().enumerate() {
                        let name = if g.app.trim().is_empty() { t!("Bilinmeyen uygulama").to_string() } else { g.app.clone() };
                        let ids: Vec<u32> = g.items.iter().filter_map(|&i| snap.toasts.get(i)).map(|t| t.id).collect();
                        let group_focus = self.stop("cal-notif-group-x", gi, cx);
                        list = list.child(
                            h_flex()
                                .group("cal-notif-group")
                                .h(px(W11_GROUP_H))
                                .flex_shrink_0()
                                .pl(px(15.0))
                                .gap(px(8.0))
                                .items_center()
                                .child(div().size(px(W11_ICON)).flex_shrink_0().when_some(pictures.get(gi).cloned().flatten(), |d, i| d.child(img(i).size(px(W11_ICON)))))
                                .child(div().flex_1().min_w_0().truncate().text_size(px(12.0)).line_height(px(16.0)).child(name))
                                .when(can_remove, |d| {
                                    d.child(
                                        win11_x(("cal-notif-group-x", gi), 40.0, &group_focus, secondary, hover_bg, ring)
                                            .group_hover("cal-notif-group", |s| s.opacity(1.0))
                                            .on_click(cx.listener(move |this, _, _, cx| this.dismiss_group(&ids, cx))),
                                    )
                                }),
                        );
                        for &ti in &g.items {
                            let Some(t) = snap.toasts.get(ti) else { continue };
                            let tid = t.id;
                            let title = t.title.clone();
                            let body = toasts::body_lines(&t.body);
                            let dismiss_focus = self.stop("cal-notif-x", tid as usize, cx);
                            let open_focus = self.stop("cal-notif-item", tid as usize, cx);
                            list = list.child(
                                v_flex()
                                    .id(("cal-notif-item", tid as usize))
                                    .group("cal-notif-item")
                                    .w_full()
                                    .mb(px(1.0))
                                    .flex_shrink_0()
                                    .bg(card_bg_subtle)
                                    .border_1()
                                    .border_color(transparent_black())
                                    .track_focus(&open_focus)
                                    .focus_visible(move |s| s.border_color(ring))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .child(
                                        h_flex()
                                            .h(px(W11_TIME_H))
                                            .pl(px(15.0))
                                            .items_center()
                                            .child(div().flex_1().min_w_0().truncate().text_size(px(12.0)).text_color(secondary).child(self.notif_when(t.created, now, today)))
                                            .when(can_remove, |d| {
                                                d.child(
                                                    win11_x(("cal-notif-x", tid as usize), W11_TIME_H, &dismiss_focus, secondary, hover_bg, ring)
                                                        .group_hover("cal-notif-item", |s| s.opacity(1.0))
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.dismiss_notif(tid, cx);
                                                        })),
                                                )
                                            }),
                                    )
                                    .child(
                                        v_flex()
                                            .px(px(15.0))
                                            .pt(px(11.0))
                                            .pb(px(15.0))
                                            .text_size(px(14.0))
                                            .line_height(px(W11_LINE_H))
                                            .when(!title.is_empty(), |d| d.child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(title)))
                                            .when(!body.is_empty(), |d| d.child(div().text_color(secondary).line_clamp(2).text_ellipsis().child(body))),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| this.open_notif_app(tid, cx))),
                            );
                        }
                    }
                    list.into_any_element()
                }
                _ => div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(secondary)
                    .child(t!("Yeni bildirim yok"))
                    .into_any_element(),
            };

            let dnd_focus = self.stop("cal-dnd", 0, cx);
            let clear_focus = self.stop("cal-clear-notifs", 0, cx);
            let notif_card = v_flex()
                .w_full()
                .h(px(notif_h))
                .flex_shrink_0()
                .overflow_hidden()
                .occlude()
                .bg(fill)
                .rounded(px(super::skin::FLYOUT_RADIUS))
                .border_1()
                .border_color(border)
                .child(
                    h_flex()
                        .h(px(W11_NOTIF_HEAD_H))
                        .pl(px(16.0))
                        .pr(px(16.6))
                        .flex_shrink_0()
                        .items_center()
                        .justify_between()
                        .child(div().text_size(px(14.0)).font_weight(FontWeight::SEMIBOLD).child(t!("Bildirimler")))
                        .child(
                            h_flex()
                                .gap(px(6.0))
                                .items_center()
                                .child(
                                    div()
                                        .id("cal-dnd")
                                        .size(px(32.0))
                                        .rounded(px(4.0))
                                        .when(self.notif_muted, |d| d.bg(look.accent))
                                        .border_1()
                                        .border_color(transparent_black())
                                        .track_focus(&dnd_focus)
                                        .focus_visible(move |s| s.border_color(ring))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .tooltip(|_, cx| rf_ui::tooltip::label(t!("Rahatsız etmeyin"), cx))
                                        .text_color(if self.notif_muted { look.on_accent } else { look.pal.text().hsla() })
                                        .child(crate::icons::windows_theme_glyph("\u{E7ED}", px(16.0)))
                                        .on_click(cx.listener(|this, _, _, cx| this.toggle_dnd(cx))),
                                )
                                .when(items_count > 0 && can_remove, |d| {
                                    d.child(
                                        div()
                                            .id("cal-clear-notifs")
                                            .h(px(24.0))
                                            .px(px(10.0))
                                            .rounded(px(4.0))
                                            .bg(card_bg_subtle)
                                            .border_1()
                                            .border_color(transparent_black())
                                            .track_focus(&clear_focus)
                                            .focus_visible(move |s| s.border_color(ring))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_xs()
                                            .text_color(look.pal.text().hsla())
                                            .hover(move |s| s.bg(hover_bg))
                                            .child(t!("Tümünü temizle"))
                                            .on_click(cx.listener(|this, _, _, cx| this.clear_all_notifs(cx))),
                                    )
                                }),
                        ),
                )
                .child(notif_content);

            let focus_rem = focus_remaining_mins(self.focus_end_epoch, now_epoch_secs());
            let focus_label = format!("{} {}", self.focus_mins, t!("dk"));
            let focus_btn_text = match focus_rem {
                Some(rem) => format!("{} ({} {})", t!("Oturumu bitir"), rem, t!("dk")),
                None => t!("Odak").to_string(),
            };
            let dec_focus = self.stop("cal-focus-dec", 0, cx);
            let inc_focus = self.stop("cal-focus-inc", 0, cx);
            let start_focus = self.stop("cal-focus-btn", 0, cx);
            let collapse_focus = self.stop("cal-collapse", 0, cx);
            let focus_row = h_flex()
                .h(px(if self.collapsed { 44.0 } else { 48.6 }))
                .pl(px(15.8))
                .pr(px(16.6))
                .flex_shrink_0()
                .border_t_1()
                .border_color(border)
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .items_center()
                        .child(
                            div()
                                .id("cal-focus-dec")
                                .size(px(24.0))
                                .rounded(px(4.0))
                                .bg(card_bg_subtle)
                                .border_1()
                                .border_color(transparent_black())
                                .track_focus(&dec_focus)
                                .focus_visible(move |s| s.border_color(ring))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .child(crate::icons::windows_theme_glyph("\u{E738}", px(12.0)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.focus_mins = this.focus_mins.saturating_sub(5).max(5);
                                    cx.notify();
                                })),
                        )
                        .child(div().w(px(80.8)).text_center().text_size(px(14.0)).font_weight(FontWeight::SEMIBOLD).child(focus_label))
                        .child(
                            div()
                                .id("cal-focus-inc")
                                .size(px(24.0))
                                .rounded(px(4.0))
                                .bg(card_bg_subtle)
                                .border_1()
                                .border_color(transparent_black())
                                .track_focus(&inc_focus)
                                .focus_visible(move |s| s.border_color(ring))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .child(crate::icons::windows_theme_glyph("\u{E710}", px(12.0)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.focus_mins = (this.focus_mins + 5).min(120);
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    h_flex()
                        .id("cal-focus-btn")
                        .h(px(24.0))
                        .min_w(px(71.2))
                        .px(px(10.0))
                        .gap(px(6.0))
                        .justify_center()
                        .rounded(px(4.0))
                        .bg(if focus_rem.is_some() { active_neutral } else { card_bg_subtle })
                        .border_1()
                        .border_color(border)
                        .track_focus(&start_focus)
                        .focus_visible(move |s| s.border_color(ring))
                        .items_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .text_xs()
                        .child(crate::icons::windows_theme_glyph(if focus_rem.is_some() { "\u{E71A}" } else { "\u{F5B0}" }, px(10.0)))
                        .child(focus_btn_text)
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_focus_session(cx))),
                );
            let cal_h = win11_cal_height(self.collapsed);
            let cal_card = v_flex()
                .w_full()
                .h(px(cal_h))
                .flex_shrink_0()
                .occlude()
                .bg(fill)
                .rounded(px(super::skin::FLYOUT_RADIUS))
                .border_1()
                .border_color(border)
                .overflow_hidden()
                .justify_between()
                .child(
                    v_flex()
                        .child(
                            h_flex()
                                .h(px(50.0))
                                .pl(px(16.0))
                                .pr(px(16.6))
                                .flex_shrink_0()
                                .items_center()
                                .justify_between()
                                .child(div().text_size(px(14.0)).font_weight(FontWeight::SEMIBOLD).child(labels.day_title().to_owned()))
                                .child(
                                    div()
                                        .id("cal-collapse")
                                        .size(px(24.0))
                                        .rounded(px(4.0))
                                        .bg(card_bg_subtle)
                                        .border_1()
                                        .border_color(transparent_black())
                                        .track_focus(&collapse_focus)
                                        .focus_visible(move |s| s.border_color(ring))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .child(crate::icons::windows_theme_glyph(if self.collapsed { "\u{E70E}" } else { "\u{E70D}" }, px(10.0)))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.set_collapsed(!this.collapsed, cx);
                                        })),
                                ),
                        )
                        .when(!self.collapsed, |d| {
                            d.child(self.render_nav11(&look, labels, border, cx)).child(self.render_grid(&look, labels, cx))
                        }),
                )
                .child(focus_row);
            return v_flex()
                .id("calendar-panel")
                .relative()
                .size_full()
                .justify_end()
                .font_family(super::skin::FONT_FAMILY)
                .gap(px(super::skin::FLYOUT_GAP))
                .opacity(frame.opacity)
                .mt(px(frame.drop_px))
                .text_color(look.pal.text().hsla())
                .text_size(px(TEXT))
                .track_focus(&self.focus)
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    let key = ev.keystroke.key.as_str();
                    if key == "escape" {
                        cx.stop_propagation();
                        cx.defer(|cx| super::panel::close(CloseCause::Escape, cx));
                    } else if key == "tab" {
                        cx.stop_propagation();
                        if ev.keystroke.modifiers.shift {
                            window.focus_prev(cx);
                        } else {
                            window.focus_next(cx);
                        }
                    } else if let Some(k) = Key::from_name(key) {
                        cx.stop_propagation();
                        this.model.key(k);
                        cx.notify();
                    }
                }))
                .child(notif_card)
                .child(cal_card)
                .into_any_element();
        }

        let body = v_flex()
            .size_full()
            .p(px(PAD))
            .gap(px(GAP))
            .opacity(frame.opacity)
            .mt(px(frame.drop_px))
            .child(
                h_flex()
                    .h(px(DATE_H))
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .child(div().text_size(px(15.0)).font_weight(FontWeight::SEMIBOLD).child(labels.long_date().to_owned())),
            )
            .child(self.render_nav(&look, labels, cx))
            .child(self.render_grid(&look, labels, cx))
            .children(self.render_agenda(&look, window))
            .child(
                div()
                    .h(px(TIME_H))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(30.))
                    .font_weight(FontWeight::LIGHT)
                    .text_color(look.pal.text().hsla())
                    .child(self.time_text()),
            )
            .children(self.render_others(&look))
            .child(self.render_link(&look, cx));
        div()
            .id("calendar-panel")
            .relative()
            .size_full()
            .when(grown.is_none(), |d| d.bg(fill))
            .when(win11, |d| {
                d.font_family(super::skin::FONT_FAMILY)
                    .rounded(px(super::skin::FLYOUT_RADIUS))
                    .border_1()
                    .border_color(super::skin::flyout_border(look.dark).hsla())
            })
            .children(grown.map(|g| super::grow_view::wash(&g, fill)))
            .children(grown.and_then(|g| super::grow_view::hairline(&g, look.pal)))
            .text_color(look.pal.text().hsla())
            .text_size(px(TEXT))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.as_str();
                if key == "escape" {
                    cx.stop_propagation();
                    cx.defer(|cx| super::panel::close(CloseCause::Escape, cx));
                } else if key == "tab" {
                    cx.stop_propagation();
                    if ev.keystroke.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                } else if let Some(k) = Key::from_name(key) {
                    cx.stop_propagation();
                    this.model.key(k);
                    cx.notify();
                }
            }))
            .child(match grown {
                Some(g) => super::grow_view::body(&g, body).into_any_element(),
                None => body.into_any_element(),
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    // (not `use super::*`: that would bring GPUI's own `test` attribute in and take the place of the built-in one)
    use super::{CalModel, FeedDay, calendar_lang, feed_colours, height, marks, ms_to_next_second, share_lines};
    use rf_win::dock::calendar::{CalendarLocale, Date, Key};

    fn d(y: i32, m: u8, day: u8) -> Date {
        Date::new(y, m, day).unwrap()
    }

    #[test]
    fn calendar_labels_use_the_selected_rustyfiles_language() {
        assert_eq!(calendar_lang(crate::i18n::Lang::System), CalendarLocale::System);
        assert_eq!(calendar_lang(crate::i18n::Lang::Tr), CalendarLocale::Turkish);
        assert_eq!(calendar_lang(crate::i18n::Lang::En), CalendarLocale::English);
        assert_eq!(calendar_lang(crate::i18n::Lang::from_code("ru-RU")), CalendarLocale::Named("ru-RU"));
    }

    #[test]
    fn a_day_is_marked_once_for_each_calendar_that_has_an_event_on_it() {
        let on = |day: u32, feeds: &[usize]| FeedDay {
            feeds: feeds.to_vec(),
            event: rf_core::ical::Occurrence { day: chrono::NaiveDate::from_ymd_opt(2026, 10, day).unwrap(), time: None, summary: String::new(), location: String::new() },
        };
        // issue 3589: a lunar calendar has an event every day, a holiday calendar on a few
        let m = marks(&[on(1, &[1]), on(1, &[0]), on(1, &[1]), on(9, &[1]), on(20, &[0, 2])]);
        assert_eq!(m.get(&d(2026, 10, 1)), Some(&vec![0, 1]), "both calendars, each once, in the setting's order");
        assert_eq!(m.get(&d(2026, 10, 9)), Some(&vec![1]));
        assert_eq!(m.get(&d(2026, 10, 20)), Some(&vec![0, 2]));
        assert_eq!(m.get(&d(2026, 10, 2)), None);
    }

    #[test]
    fn calendars_have_colours_of_their_own_and_the_first_keeps_the_accent() {
        // blue, orange, green, red, purple, grey
        for accent in [0x0A84FF, 0xFF9F0A, 0x30D158, 0xFF453A, 0xBF5AF2, 0x8E8E93] {
            let accent = gpui::Hsla::from(gpui::rgb(accent));
            let shown = feed_colours(&[None; 5], accent);
            assert_eq!(shown[0], accent);
            for (i, a) in shown.iter().enumerate() {
                for b in &shown[i + 1..] {
                    let turn = (a.h - b.h).abs();
                    assert!(turn.min(1.0 - turn) > 0.05 || (a.s - b.s).abs() > 0.3, "{a:?} and {b:?} look alike");
                }
            }
            assert_eq!(feed_colours(&[None; 100], accent).len(), 100, "any number of addresses has a colour");
        }
    }

    #[test]
    fn a_colour_the_user_chose_is_kept_and_not_given_to_another_calendar() {
        let accent = gpui::Hsla::from(gpui::rgb(0x0A84FF));
        let hsla = |c: u32| gpui::Hsla::from(gpui::rgb(c));
        // the second would have been orange, which the third chose
        let shown = feed_colours(&[None, None, Some(0xFF9F0A)], accent);
        assert_eq!((shown[0], shown[2]), (accent, hsla(0xFF9F0A)));
        assert_ne!(shown[1], shown[2]);
        assert_eq!(feed_colours(&[Some(0x123456), Some(0x123456)], accent), [hsla(0x123456), hsla(0x123456)], "the user's own word, the first one's too");
    }

    #[test]
    fn a_long_event_has_the_lines_the_day_leaves_free() {
        assert_eq!(share_lines(&[2, 1, 1], 4), [2, 1, 1], "three events: the free line goes to the long one");
        assert_eq!(share_lines(&[1, 3], 4), [1, 3]);
        assert_eq!(share_lines(&[4, 2], 4), [2, 2], "two long ones share");
        assert_eq!(share_lines(&[9], 4), [4]);
        assert_eq!(share_lines(&[2, 2, 2], 3), [1, 1, 1], "more events than shown: the last line says how many");
        assert_eq!(share_lines(&[1], 4), [1]);
        assert!(share_lines(&[], 4).is_empty());
    }

    #[test]
    fn the_panel_opens_on_today_and_home_and_the_title_come_back_to_it() {
        let mut m = CalModel::new(d(2026, 11, 12));
        assert_eq!(m.chosen, d(2026, 11, 12));
        m.key(Key::PageUp);
        m.key(Key::Left);
        assert_eq!(m.chosen, d(2026, 10, 11));
        m.key(Key::Home);
        assert_eq!(m.chosen, m.today);
        m.step_month(3);
        assert_eq!(m.chosen, d(2027, 2, 12));
        m.go_today();
        assert_eq!(m.chosen, m.today);
    }

    #[test]
    fn the_month_buttons_stop_at_the_ends_of_the_years() {
        let mut m = CalModel::new(d(1900, 1, 15));
        assert!(!m.can_step(-1));
        assert!(m.can_step(1));
        m.step_month(-1);
        assert_eq!(m.chosen, d(1900, 1, 1), "held inside the years");
        let mut m = CalModel::new(d(2100, 12, 15));
        assert!(!m.can_step(1));
        assert!(m.can_step(-1));
        m.step_month(1);
        assert_eq!(m.chosen.year, 2100);
        let m = CalModel::new(d(2026, 6, 15));
        assert!(m.can_step(-1) && m.can_step(1));
    }

    #[test]
    fn a_click_on_a_dimmed_day_moves_to_its_month() {
        let mut m = CalModel::new(d(2026, 11, 12));
        let grid = m.grid(0);
        let first = grid[0][0];
        assert!(!first.in_month, "26 October is in the grid of November");
        m.pick(first.date);
        assert_eq!(m.grid(0)[1][0].date.month, 10, "the grid is October's now");
    }

    #[test]
    fn a_panel_left_open_over_midnight_follows_the_day_only_if_it_was_on_today() {
        let mut m = CalModel::new(d(2026, 11, 12));
        m.new_day(d(2026, 11, 13));
        assert_eq!((m.chosen, m.today), (d(2026, 11, 13), d(2026, 11, 13)));
        let mut m = CalModel::new(d(2026, 11, 12));
        m.key(Key::Right);
        m.key(Key::Right);
        m.new_day(d(2026, 11, 13));
        assert_eq!(m.chosen, d(2026, 11, 14), "the user moved away: left where they put it");
        assert_eq!(m.today, d(2026, 11, 13));
    }

    #[test]
    fn the_seconds_tick_on_the_second() {
        assert_eq!(ms_to_next_second(0), 1000);
        assert_eq!(ms_to_next_second(250), 750);
        assert_eq!(ms_to_next_second(999), 1);
        assert_eq!(ms_to_next_second(5000), 1, "a bad reading still waits");
    }

    #[test]
    fn the_height_does_not_depend_on_the_month() {
        // six rows always: February 2026 (four weeks exactly) and a month that needs six rows are the same height
        assert!(height() > 380.0 && height() < 520.0, "{}", height());
        assert_eq!(CalModel::new(d(2026, 2, 1)).grid(0).len(), 6);
        assert_eq!(CalModel::new(d(2026, 8, 1)).grid(0).len(), 6);
    }

    #[test]
    fn focus_remaining_mins_and_win11_notif_card_height() {
        assert_eq!(super::focus_remaining_mins(None, 100), None);
        assert_eq!(super::focus_remaining_mins(Some(100), 100), None);
        assert_eq!(super::focus_remaining_mins(Some(99), 100), None);
        assert_eq!(super::focus_remaining_mins(Some(101), 100), Some(1));
        assert_eq!(super::focus_remaining_mins(Some(160), 100), Some(1));
        assert_eq!(super::focus_remaining_mins(Some(161), 100), Some(2));
        assert_eq!(super::focus_remaining_mins(Some(1900), 100), Some(30));

        assert_eq!(super::win11_notif_height(0.0, 420.0), 120.0);
        let one = super::W11_GROUP_H + super::win11_item_height("Title", "One line");
        assert_eq!(super::win11_item_height("Title", "One line"), 100.0);
        assert_eq!(super::win11_item_height("Title", &"word ".repeat(40)), 120.0, "two lines at most");
        let grown = super::win11_notif_height(one, 420.0);
        assert!(grown > 120.0 && grown < 420.0, "grown={grown}");
        assert_eq!(super::win11_notif_height(30.0 * one, 420.0), 420.0);
        assert_eq!(super::win11_cal_height(false), 462.0);
        assert_eq!(super::win11_cal_height(true), 96.0);
    }

    #[test]
    fn focus_start_persists_before_muting_and_end_keeps_record_on_restore_failure() {
        use super::SetOutcome;
        use std::cell::RefCell;
        // Start: must read, then save, then mute in strict order.
        let events = RefCell::new(Vec::new());
        let got = super::focus_start_step(
            500,
            || {
                events.borrow_mut().push("read");
                Some(false)
            },
            |e, p| {
                events.borrow_mut().push("save");
                assert_eq!((e, p), (Some(500), Some(false)));
                true
            },
            |on| {
                events.borrow_mut().push("mute");
                assert!(!on);
                SetOutcome::Applied
            },
        );
        assert_eq!(got, Some(false));
        assert_eq!(*events.borrow(), vec!["read", "save", "mute"]);

        // Start: if saving fails, never mute.
        let mut muted = false;
        let got = super::focus_start_step(500, || Some(false), |_, _| false, |_| { muted = true; SetOutcome::Applied });
        assert_eq!(got, None);
        assert!(!muted);

        // Start: if reading real previous state fails, abort.
        let got = super::focus_start_step(500, || None, |_, _| panic!("must not save"), |_| panic!("must not mute"));
        assert_eq!(got, None);

        // End: if restoring fails, do NOT clear recovery record.
        let mut cleared = false;
        assert!(!super::focus_end_step(false, |_| false, |_, _| { cleared = true; true }));
        assert!(!cleared);

        // End: restores previous state (prev_dnd = true -> banners_enabled = false), then clears record.
        let order = RefCell::new(Vec::new());
        assert!(super::focus_end_step(
            true,
            |on| {
                order.borrow_mut().push("restore");
                assert!(!on);
                true
            },
            |e, p| {
                order.borrow_mut().push("clear");
                assert_eq!((e, p), (None, None));
                true
            },
        ));
        assert_eq!(*order.borrow(), vec!["restore", "clear"]);
    }

    #[test]
    fn focus_start_keeps_recovery_for_an_unverified_write_and_clears_it_for_rejection() {
        use super::SetOutcome;
        for (outcome, expected) in [
            (SetOutcome::Unverified, (Some(500), Some(false))),
            (SetOutcome::Rejected, (None, None)),
        ] {
            let mut record = (None, None);
            let got = super::focus_start_step(
                500,
                || Some(false),
                |end, prev| {
                    record = (end, prev);
                    true
                },
                |_| outcome,
            );
            assert_eq!(got, None);
            assert_eq!(record, expected);
        }
    }
}
