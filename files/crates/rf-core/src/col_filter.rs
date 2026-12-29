//! The filters of a column header, as File Explorer has them: tick boxes under Name, Date modified, Size and Type, with the number of
//! items each box holds. Boxes of one column add up (A–H *or* Q–Z); columns narrow each other (that *and* "Today").
//!
//! Nothing here reads the clock or the disk: the caller passes `now_ms`. The day, week, month and year borders are those of the
//! local calendar, with weeks starting on Monday as Group by date has them.

use std::collections::HashMap;

use chrono::{Datelike, Local, NaiveDate, TimeZone};
use unicode_normalization::UnicodeNormalization as _;

use crate::entry::Entry;
use crate::sort::natural_cmp;
use crate::tr::tr;

/// [`type_key`] of a folder.
pub const FOLDER_TYPE_KEY: &str = "folder";
/// [`type_key`] of a file without an extension.
pub const NO_EXT_TYPE_KEY: &str = "file";

const KB: u64 = 1024;
const MB: u64 = 1024 * KB;
const GB: u64 = 1024 * MB;

/// The column a filter belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColFilterKind {
    Name,
    Date,
    Size,
    Type,
}

impl ColFilterKind {
    pub const ALL: [ColFilterKind; 4] = [ColFilterKind::Name, ColFilterKind::Date, ColFilterKind::Size, ColFilterKind::Type];

    /// The column's header.
    pub fn label(self) -> &'static str {
        match self {
            ColFilterKind::Name => tr("Ad"),
            ColFilterKind::Date => tr("Değiştirme tarihi"),
            ColFilterKind::Size => tr("Boyut"),
            ColFilterKind::Type => tr("Tür"),
        }
    }
}

/// The boxes under Name, by the first character of the name shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NameBucket {
    /// Digits, punctuation, and letters of other alphabets.
    ZeroToNineAndSymbols,
    AToH,
    IToP,
    QToZ,
}

impl NameBucket {
    pub const ALL: [NameBucket; 4] = [NameBucket::ZeroToNineAndSymbols, NameBucket::AToH, NameBucket::IToP, NameBucket::QToZ];

    /// A letter with a mark counts as the letter it is written on ("Çizim" is under C, "Şema" under S, "İzin" under I).
    pub fn of(name: &str) -> NameBucket {
        let Some(first) = name.chars().next() else { return NameBucket::ZeroToNineAndSymbols };
        let base = match first {
            // letters Unicode does not take apart into a base and a mark
            'ı' => 'i',
            'ø' | 'Ø' | 'œ' | 'Œ' => 'o',
            'æ' | 'Æ' => 'a',
            'ł' | 'Ł' => 'l',
            'đ' | 'Đ' => 'd',
            'ß' | 'ẞ' => 's',
            c => std::iter::once(c).nfd().next().unwrap_or(c),
        };
        match base.to_ascii_lowercase() {
            'a'..='h' => NameBucket::AToH,
            'i'..='p' => NameBucket::IToP,
            'q'..='z' => NameBucket::QToZ,
            _ => NameBucket::ZeroToNineAndSymbols,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            NameBucket::ZeroToNineAndSymbols => "0–9 / #",
            NameBucket::AToH => "A–H",
            NameBucket::IToP => "I–P",
            NameBucket::QToZ => "Q–Z",
        }
    }
}

/// The boxes under Date modified. They do not overlap: an item of yesterday is not also "earlier this week".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DateBucket {
    /// Today, and anything dated later than now.
    Today,
    Yesterday,
    EarlierThisWeek,
    EarlierThisMonth,
    EarlierThisYear,
    LongTimeAgo,
}

impl DateBucket {
    pub const ALL: [DateBucket; 6] = [
        DateBucket::Today,
        DateBucket::Yesterday,
        DateBucket::EarlierThisWeek,
        DateBucket::EarlierThisMonth,
        DateBucket::EarlierThisYear,
        DateBucket::LongTimeAgo,
    ];

    /// `None` for an unknown date (0). A negative time is a real date before 1970 (issue 2615).
    pub fn of(modified_ms: i64, now_ms: i64) -> Option<DateBucket> {
        DateBounds::new(now_ms).bucket(modified_ms)
    }

    pub fn label(self) -> &'static str {
        match self {
            DateBucket::Today => tr("Bugün"),
            DateBucket::Yesterday => tr("Dün"),
            DateBucket::EarlierThisWeek => tr("Bu hafta"),
            DateBucket::EarlierThisMonth => tr("Bu ay"),
            DateBucket::EarlierThisYear => tr("Bu yıl"),
            DateBucket::LongTimeAgo => tr("Daha eski"),
        }
    }
}

/// Where today, this week, this month and this year begin, worked out once for a whole list: an entry is then placed by comparing
/// numbers, with no calendar arithmetic per entry.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DateBounds {
    pub(crate) today: i64,
    pub(crate) yesterday: i64,
    pub(crate) week: i64,
    pub(crate) month: i64,
    pub(crate) year: i64,
}

impl DateBounds {
    pub(crate) fn new(now_ms: i64) -> Self {
        let today = Local.timestamp_millis_opt(now_ms).single().map(|t| t.date_naive()).unwrap_or_default();
        let back = |days: u32| today.checked_sub_days(chrono::Days::new(u64::from(days))).unwrap_or(today);
        Self {
            today: local_midnight_ms(today),
            yesterday: local_midnight_ms(back(1)),
            week: local_midnight_ms(back(today.weekday().num_days_from_monday())),
            month: local_midnight_ms(today.with_day(1).unwrap_or(today)),
            year: local_midnight_ms(NaiveDate::from_ymd_opt(today.year(), 1, 1).unwrap_or(today)),
        }
    }

    pub(crate) fn bucket(&self, ms: i64) -> Option<DateBucket> {
        if ms == 0 {
            return None;
        }
        // (the order matters: on a Monday "yesterday" is before the week began, on the 1st before the month did)
        Some(if ms >= self.today {
            DateBucket::Today
        } else if ms >= self.yesterday {
            DateBucket::Yesterday
        } else if ms >= self.week {
            DateBucket::EarlierThisWeek
        } else if ms >= self.month {
            DateBucket::EarlierThisMonth
        } else if ms >= self.year {
            DateBucket::EarlierThisYear
        } else {
            DateBucket::LongTimeAgo
        })
    }
}

/// The first moment of a local day. A few time zones skip midnight when the clocks go forward: the day then begins an hour later.
pub(crate) fn local_midnight_ms(day: NaiveDate) -> i64 {
    let at = |hour| day.and_hms_opt(hour, 0, 0).and_then(|t| Local.from_local_datetime(&t).earliest());
    at(0).or_else(|| at(1)).map_or(0, |t| t.timestamp_millis())
}

/// The boxes under Size. The borders are those of Group by size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SizeBucket {
    /// 0 bytes.
    Empty,
    /// Under 16 KB.
    Tiny,
    /// 16 KB up to 1 MB.
    Small,
    /// Over 1 MB up to 128 MB.
    Medium,
    /// Over 128 MB up to 1 GB.
    Large,
    /// Over 1 GB up to 4 GB.
    Huge,
    /// Over 4 GB.
    Gigantic,
    /// A folder: a listing does not know what is in it.
    Unspecified,
}

impl SizeBucket {
    pub const ALL: [SizeBucket; 8] = [
        SizeBucket::Empty,
        SizeBucket::Tiny,
        SizeBucket::Small,
        SizeBucket::Medium,
        SizeBucket::Large,
        SizeBucket::Huge,
        SizeBucket::Gigantic,
        SizeBucket::Unspecified,
    ];

    /// The bucket of a file of `size` bytes.
    pub fn of_size(size: u64) -> SizeBucket {
        match size {
            0 => SizeBucket::Empty,
            s if s < 16 * KB => SizeBucket::Tiny,
            s if s <= MB => SizeBucket::Small,
            s if s <= 128 * MB => SizeBucket::Medium,
            s if s <= GB => SizeBucket::Large,
            s if s <= 4 * GB => SizeBucket::Huge,
            _ => SizeBucket::Gigantic,
        }
    }

    pub fn of(entry: &Entry) -> SizeBucket {
        if entry.is_dir() { SizeBucket::Unspecified } else { SizeBucket::of_size(entry.size) }
    }

    pub fn label(self) -> &'static str {
        match self {
            SizeBucket::Empty => tr("Boş"),
            SizeBucket::Tiny => tr("Çok küçük (< 16 KB)"),
            SizeBucket::Small => tr("Küçük (≤ 1 MB)"),
            SizeBucket::Medium => tr("Orta (≤ 128 MB)"),
            SizeBucket::Large => tr("Büyük (≤ 1 GB)"),
            SizeBucket::Huge => tr("Çok büyük (≤ 4 GB)"),
            SizeBucket::Gigantic => tr("Devasa (> 4 GB)"),
            SizeBucket::Unspecified => tr("Belirtilmemiş"),
        }
    }
}

/// The box under Type an entry belongs to: [`FOLDER_TYPE_KEY`], [`NO_EXT_TYPE_KEY`] or its lower-case extension. The two extensions
/// that would read as those words keep their dot (`.folder`, `.file`), so that `x.file` is not taken for a file with no extension.
pub fn type_key(entry: &Entry) -> std::borrow::Cow<'_, str> {
    if entry.is_dir() {
        return FOLDER_TYPE_KEY.into();
    }
    match &*entry.ext {
        "" => NO_EXT_TYPE_KEY.into(),
        e @ (FOLDER_TYPE_KEY | NO_EXT_TYPE_KEY) => format!(".{e}").into(),
        e => e.into(),
    }
}

/// What a [`type_key`] is called beside its box.
pub fn type_key_label(key: &str) -> String {
    match key {
        FOLDER_TYPE_KEY => tr("Klasör").to_string(),
        NO_EXT_TYPE_KEY => tr("Dosya").to_string(),
        ext => ext.trim_start_matches('.').to_uppercase(),
    }
}

/// How many items each box holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterFacets {
    /// Every bucket, in the order of [`NameBucket::ALL`], empty ones too (a ticked box must stay on screen to be unticked).
    pub names: Vec<(NameBucket, usize)>,
    /// In the order of [`DateBucket::ALL`]. Items of unknown date are in none.
    pub dates: Vec<(DateBucket, usize)>,
    /// In the order of [`SizeBucket::ALL`].
    pub sizes: Vec<(SizeBucket, usize)>,
    /// The types there are, the most common first, equal ones by name.
    pub types: Vec<(String, usize)>,
}

impl FilterFacets {
    pub fn name(&self, b: NameBucket) -> usize {
        self.names.iter().find(|(k, _)| *k == b).map_or(0, |(_, n)| *n)
    }
    pub fn date(&self, b: DateBucket) -> usize {
        self.dates.iter().find(|(k, _)| *k == b).map_or(0, |(_, n)| *n)
    }
    pub fn size(&self, b: SizeBucket) -> usize {
        self.sizes.iter().find(|(k, _)| *k == b).map_or(0, |(_, n)| *n)
    }
    pub fn type_count(&self, key: &str) -> usize {
        self.types.iter().find(|(k, _)| k == key).map_or(0, |(_, n)| *n)
    }
}

/// The ticked boxes. An empty list: that column filters nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColumnFilters {
    pub names: Vec<NameBucket>,
    pub dates: Vec<DateBucket>,
    pub sizes: Vec<SizeBucket>,
    /// [`type_key`] values.
    pub types: Vec<String>,
}

fn toggle<T: PartialEq>(list: &mut Vec<T>, value: T) {
    match list.iter().position(|v| *v == value) {
        Some(i) => {
            list.remove(i);
        }
        None => list.push(value),
    }
}

impl ColumnFilters {
    pub fn is_empty(&self) -> bool {
        self.active_count() == 0
    }

    /// The number of ticked boxes in all columns.
    pub fn active_count(&self) -> usize {
        self.names.len() + self.dates.len() + self.sizes.len() + self.types.len()
    }

    /// Does `column` have a box ticked? (The mark on its header.)
    pub fn is_active(&self, column: ColFilterKind) -> bool {
        match column {
            ColFilterKind::Name => !self.names.is_empty(),
            ColFilterKind::Date => !self.dates.is_empty(),
            ColFilterKind::Size => !self.sizes.is_empty(),
            ColFilterKind::Type => !self.types.is_empty(),
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn clear_column(&mut self, column: ColFilterKind) {
        match column {
            ColFilterKind::Name => self.names.clear(),
            ColFilterKind::Date => self.dates.clear(),
            ColFilterKind::Size => self.sizes.clear(),
            ColFilterKind::Type => self.types.clear(),
        }
    }

    pub fn toggle_name(&mut self, bucket: NameBucket) {
        toggle(&mut self.names, bucket);
    }
    pub fn toggle_date(&mut self, bucket: DateBucket) {
        toggle(&mut self.dates, bucket);
    }
    pub fn toggle_size(&mut self, bucket: SizeBucket) {
        toggle(&mut self.sizes, bucket);
    }
    pub fn toggle_type(&mut self, key: &str) {
        toggle(&mut self.types, key.to_lowercase());
    }

    /// The filters ready for a whole list at `now_ms`.
    pub fn matcher(&self, now_ms: i64) -> ColumnMatcher<'_> {
        ColumnMatcher { filters: self, bounds: (!self.dates.is_empty()).then(|| DateBounds::new(now_ms)) }
    }

    /// Does `entry` stay? For more than a few entries use [`matcher`](Self::matcher) or [`filter_indices`](Self::filter_indices).
    pub fn matches(&self, entry: &Entry, now_ms: i64) -> bool {
        self.matcher(now_ms).accepts(entry)
    }

    /// The indices of `sorted` whose entries stay, in the order of `sorted` (as [`crate::entry::Filter::filter_indices`]).
    pub fn filter_indices(&self, entries: &[Entry], sorted: &[u32], now_ms: i64) -> Vec<u32> {
        let matcher = self.matcher(now_ms);
        sorted.iter().copied().filter(|&i| matcher.accepts(&entries[i as usize])).collect()
    }

    /// The numbers beside the boxes, in one pass over `entries`.
    pub fn facet_counts(entries: &[Entry], now_ms: i64) -> FilterFacets {
        let bounds = DateBounds::new(now_ms);
        let mut names = [0usize; NameBucket::ALL.len()];
        let mut dates = [0usize; DateBucket::ALL.len()];
        let mut sizes = [0usize; SizeBucket::ALL.len()];
        let mut types: HashMap<std::borrow::Cow<str>, usize> = HashMap::new();
        for e in entries {
            names[NameBucket::of(e.shown()) as usize] += 1;
            if let Some(d) = bounds.bucket(e.modified_ms) {
                dates[d as usize] += 1;
            }
            sizes[SizeBucket::of(e) as usize] += 1;
            *types.entry(type_key(e)).or_insert(0) += 1;
        }
        let mut types: Vec<(String, usize)> = types.into_iter().map(|(k, n)| (k.into_owned(), n)).collect();
        types.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| natural_cmp(&a.0, &b.0)));
        FilterFacets {
            names: NameBucket::ALL.into_iter().zip(names).collect(),
            dates: DateBucket::ALL.into_iter().zip(dates).collect(),
            sizes: SizeBucket::ALL.into_iter().zip(sizes).collect(),
            types,
        }
    }

    /// One badge for each column that filters, with the ticked boxes in the order the column lists them; its close button is
    /// [`clear_column`](Self::clear_column).
    pub fn summary_chips(&self) -> Vec<(ColFilterKind, String)> {
        fn picked<T: Copy + PartialEq>(all: &[T], on: &[T], label: fn(T) -> &'static str) -> String {
            all.iter().filter(|v| on.contains(v)).map(|&v| label(v)).collect::<Vec<_>>().join(", ")
        }
        ColFilterKind::ALL
            .into_iter()
            .filter(|&c| self.is_active(c))
            .map(|c| {
                let values = match c {
                    ColFilterKind::Name => picked(&NameBucket::ALL, &self.names, NameBucket::label),
                    ColFilterKind::Date => picked(&DateBucket::ALL, &self.dates, DateBucket::label),
                    ColFilterKind::Size => picked(&SizeBucket::ALL, &self.sizes, SizeBucket::label),
                    ColFilterKind::Type => self.types.iter().map(|t| type_key_label(t)).collect::<Vec<_>>().join(", "),
                };
                (c, format!("{}: {values}", c.label()))
            })
            .collect()
    }
}

/// [`ColumnFilters`] with the date borders worked out (see [`ColumnFilters::matcher`]).
#[derive(Debug, Clone, Copy)]
pub struct ColumnMatcher<'a> {
    filters: &'a ColumnFilters,
    bounds: Option<DateBounds>,
}

impl ColumnMatcher<'_> {
    pub fn accepts(&self, e: &Entry) -> bool {
        let f = self.filters;
        (f.names.is_empty() || f.names.contains(&NameBucket::of(e.shown())))
            && (f.sizes.is_empty() || f.sizes.contains(&SizeBucket::of(e)))
            && (f.types.is_empty() || {
                let key = type_key(e);
                f.types.iter().any(|t| *t == key)
            })
            && self.bounds.is_none_or(|b| b.bucket(e.modified_ms).is_some_and(|d| f.dates.contains(&d)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::EntryKind;

    /// A local time, so that the tests read the same in every time zone.
    fn at(y: i32, m: u32, d: u32, h: u32) -> i64 {
        Local.with_ymd_and_hms(y, m, d, h, 0, 0).earliest().unwrap().timestamp_millis()
    }

    fn file(name: &str, size: u64, modified: i64) -> Entry {
        Entry::new(name, EntryKind::File, size, modified, 0, 0)
    }

    fn dir(name: &str, modified: i64) -> Entry {
        Entry::new(name, EntryKind::Dir, 0, modified, 0, 0)
    }

    #[test]
    fn a_name_is_placed_by_its_first_letter_without_marks_or_case() {
        use NameBucket::*;
        for (name, want) in [
            ("apple", AToH), ("Hotel", AToH), ("Çizim", AToH), ("éclair", AToH), ("Ğ", AToH), ("Æble", AToH),
            ("izin", IToP), ("İzin", IToP), ("ışık", IToP), ("Ötüken", IToP), ("Øre", IToP), ("Łódź", IToP), ("Pdf", IToP),
            ("quit", QToZ), ("Şema", QToZ), ("Über", QToZ), ("ßtraße", QToZ), ("zz", QToZ),
            ("1 report", ZeroToNineAndSymbols), ("_tmp", ZeroToNineAndSymbols), (".git", ZeroToNineAndSymbols),
            ("документ", ZeroToNineAndSymbols), ("写真", ZeroToNineAndSymbols), ("", ZeroToNineAndSymbols),
        ] {
            assert_eq!(NameBucket::of(name), want, "{name}");
        }
        // a name written decomposed (macOS) goes to the same box
        assert_eq!(NameBucket::of("O\u{308}tu\u{308}ken"), IToP);
    }

    #[test]
    fn the_localized_name_shown_is_what_the_name_column_filters() {
        let mut e = dir("Downloads", 0);
        e.label = Some("İndirilenler".into());
        let f = ColumnFilters { names: vec![NameBucket::IToP], ..Default::default() };
        assert!(f.matches(&e, 0));
    }

    #[test]
    fn dates_fall_on_the_local_calendars_borders() {
        use DateBucket::*;
        // Thursday 17 December 2026
        let now = at(2026, 12, 17, 15);
        let of = |ms| DateBucket::of(ms, now);
        assert_eq!(of(at(2026, 12, 17, 0)), Some(Today), "midnight belongs to the day it begins");
        assert_eq!(of(at(2026, 12, 17, 0) - 1), Some(Yesterday));
        assert_eq!(of(at(2027, 3, 1, 12)), Some(Today), "a date later than now");
        assert_eq!(of(at(2026, 12, 16, 0)), Some(Yesterday));
        assert_eq!(of(at(2026, 12, 16, 0) - 1), Some(EarlierThisWeek));
        assert_eq!(of(at(2026, 12, 14, 0)), Some(EarlierThisWeek), "Monday");
        assert_eq!(of(at(2026, 12, 14, 0) - 1), Some(EarlierThisMonth), "Sunday is the week before");
        assert_eq!(of(at(2026, 12, 1, 0)), Some(EarlierThisMonth));
        assert_eq!(of(at(2026, 12, 1, 0) - 1), Some(EarlierThisYear));
        assert_eq!(of(at(2026, 1, 1, 0)), Some(EarlierThisYear));
        assert_eq!(of(at(2026, 1, 1, 0) - 1), Some(LongTimeAgo));
        assert_eq!(of(-86_400_000), Some(LongTimeAgo), "before 1970 is a date");
        assert_eq!(of(0), None, "0 is no date");
    }

    #[test]
    fn a_week_or_yesterday_that_crosses_a_month_or_year_stays_recent() {
        // Friday 1 January 2027: the week began on Monday 28 December 2026
        let now = at(2027, 1, 1, 9);
        assert_eq!(DateBucket::of(at(2026, 12, 31, 9), now), Some(DateBucket::Yesterday));
        assert_eq!(DateBucket::of(at(2026, 12, 29, 9), now), Some(DateBucket::EarlierThisWeek));
        assert_eq!(DateBucket::of(at(2026, 12, 27, 9), now), Some(DateBucket::LongTimeAgo));
        // Monday: yesterday is last week's Sunday
        let monday = at(2026, 12, 14, 9);
        assert_eq!(DateBucket::of(at(2026, 12, 13, 9), monday), Some(DateBucket::Yesterday));
    }

    #[test]
    fn sizes_change_bucket_exactly_at_the_borders() {
        use SizeBucket::*;
        for (size, want) in [
            (0, Empty), (1, Tiny), (16 * KB - 1, Tiny), (16 * KB, Small), (MB, Small), (MB + 1, Medium), (128 * MB, Medium),
            (128 * MB + 1, Large), (GB, Large), (GB + 1, Huge), (4 * GB, Huge), (4 * GB + 1, Gigantic), (u64::MAX, Gigantic),
        ] {
            assert_eq!(SizeBucket::of_size(size), want, "{size}");
        }
        assert_eq!(SizeBucket::of(&dir("x", 0)), Unspecified, "a folder is not an empty file");
    }

    #[test]
    fn type_keys() {
        assert_eq!(type_key(&dir("a.pdf", 0)), "folder");
        assert_eq!(type_key(&file("A.PDF", 1, 0)), "pdf");
        assert_eq!(type_key(&file("README", 1, 0)), "file");
        assert_eq!(type_key(&file(".gitignore", 1, 0)), "file");
        assert_eq!(type_key(&file("x.file", 1, 0)), ".file");
        assert_eq!(type_key(&file("x.folder", 1, 0)), ".folder");
        assert_eq!(type_key_label("pdf"), "PDF");
        assert_eq!(type_key_label(".file"), "FILE");
        assert_eq!(type_key_label("file"), "Dosya");
        assert_eq!(type_key_label("folder"), "Klasör");
    }

    #[test]
    fn boxes_of_a_column_add_up_and_columns_narrow_each_other() {
        let now = at(2026, 12, 17, 15);
        let entries = [
            file("alpha.pdf", 100, at(2026, 12, 17, 9)),
            file("beta.png", 2 * MB, at(2026, 12, 17, 9)),
            file("quartz.pdf", 100, at(2026, 12, 16, 9)),
            file("zulu.pdf", 100, at(2020, 1, 1, 9)),
            dir("archive", at(2026, 12, 17, 9)),
        ];
        let kept = |f: &ColumnFilters| entries.iter().filter(|e| f.matches(e, now)).map(|e| e.name.to_string()).collect::<Vec<_>>();
        let mut f = ColumnFilters::default();
        assert_eq!(kept(&f).len(), 5, "nothing ticked keeps everything");
        f.toggle_type("PDF");
        assert_eq!(kept(&f), ["alpha.pdf", "quartz.pdf", "zulu.pdf"]);
        f.toggle_date(DateBucket::Today);
        f.toggle_date(DateBucket::Yesterday);
        assert_eq!(kept(&f), ["alpha.pdf", "quartz.pdf"]);
        f.toggle_name(NameBucket::QToZ);
        assert_eq!(kept(&f), ["quartz.pdf"]);
        f.toggle_size(SizeBucket::Medium);
        assert_eq!(kept(&f), Vec::<String>::new());
        f.clear_column(ColFilterKind::Size);
        f.clear_column(ColFilterKind::Name);
        f.toggle_type("folder");
        assert_eq!(kept(&f), ["alpha.pdf", "quartz.pdf", "archive"]);
        assert_eq!(f.active_count(), 4);
        // ticking again unticks
        f.toggle_type("folder");
        f.toggle_type("pdf");
        assert!(f.types.is_empty() && !f.is_active(ColFilterKind::Type) && f.is_active(ColFilterKind::Date));
        f.clear();
        assert!(f.is_empty());
    }

    #[test]
    fn an_unknown_date_is_in_no_date_box() {
        let now = at(2026, 12, 17, 15);
        let e = file("a", 1, 0);
        for b in DateBucket::ALL {
            let f = ColumnFilters { dates: vec![b], ..Default::default() };
            assert!(!f.matches(&e, now), "{b:?}");
        }
        assert!(ColumnFilters::default().matches(&e, now));
    }

    #[test]
    fn filter_indices_keeps_the_sorted_order() {
        let entries = [file("b.txt", 1, 1), file("x.png", 1, 1), file("a.txt", 1, 1)];
        let f = ColumnFilters { types: vec!["txt".into()], ..Default::default() };
        assert_eq!(f.filter_indices(&entries, &[2, 1, 0], 0), [2, 0]);
    }

    #[test]
    fn facets_count_every_box_and_order_the_types_by_how_common_they_are() {
        let now = at(2026, 12, 17, 15);
        let entries = [
            file("a.txt", 0, at(2026, 12, 17, 9)),
            file("b.txt", 10, at(2026, 12, 16, 9)),
            file("c.jpg", 2 * MB, at(2019, 1, 1, 9)),
            file("d10.md10", 10, 0),
            file("e2.md2", 10, 0),
            dir("Zoo", at(2026, 12, 17, 9)),
        ];
        let c = ColumnFilters::facet_counts(&entries, now);
        assert_eq!(c.names.len(), 4);
        assert_eq!((c.name(NameBucket::AToH), c.name(NameBucket::QToZ), c.name(NameBucket::IToP)), (5, 1, 0));
        assert_eq!((c.date(DateBucket::Today), c.date(DateBucket::Yesterday), c.date(DateBucket::LongTimeAgo)), (2, 1, 1));
        assert_eq!(c.dates.iter().map(|d| d.1).sum::<usize>(), 4, "the two without a date are in none");
        assert_eq!((c.size(SizeBucket::Empty), c.size(SizeBucket::Tiny), c.size(SizeBucket::Medium), c.size(SizeBucket::Unspecified)), (1, 3, 1, 1));
        assert_eq!(c.sizes.iter().map(|s| s.1).sum::<usize>(), entries.len());
        let types: Vec<(&str, usize)> = c.types.iter().map(|(k, n)| (k.as_str(), *n)).collect();
        assert_eq!(types, [("txt", 2), ("folder", 1), ("jpg", 1), ("md2", 1), ("md10", 1)]);
        assert_eq!(c.type_count("txt"), 2);
        assert_eq!(c.type_count("nope"), 0);
        assert_eq!(ColumnFilters::facet_counts(&[], now).types, []);
    }

    #[test]
    fn a_badge_for_each_column_that_filters() {
        let mut f = ColumnFilters::default();
        assert!(f.summary_chips().is_empty());
        f.toggle_type("pdf");
        f.toggle_type("folder");
        f.toggle_name(NameBucket::QToZ);
        f.toggle_name(NameBucket::AToH);
        assert_eq!(
            f.summary_chips(),
            [(ColFilterKind::Name, "Ad: A–H, Q–Z".to_string()), (ColFilterKind::Type, "Tür: PDF, Klasör".to_string())],
        );
    }
}
