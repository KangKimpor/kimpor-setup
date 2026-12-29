//! The search box's filter chips (Date modified, Kind, Size) and the text in the box, each made from the other.
//!
//! A chip writes the words Windows Search and our own search already read: `kind:picture` (the app turns it into an `ext:` list,
//! `rf-app`'s `search_kinds`), `size:small`, `modified:thisweek`. [`StructuredSearch::parse`] takes those words out of a typed
//! text; everything else (the name, quoted phrases, `ext:`, `tag:`, `size:>10MB`) stays as typed and goes back in
//! [`StructuredSearch::to_query`].
//!
//! Our own name search reads no `size:` or `modified:`: give it [`StructuredSearch::name_query`] and test each hit with
//! [`StructuredSearch::matches_entry`].

use std::collections::HashSet;

use crate::col_filter::{DateBounds, SizeBucket};
use crate::entry::Entry;
use crate::tr::tr;

/// Where the search looks. Not part of the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SearchScope {
    #[default]
    CurrentFolder,
    Subfolders,
    ThisPc,
}

impl SearchScope {
    pub const ALL: [SearchScope; 3] = [SearchScope::CurrentFolder, SearchScope::Subfolders, SearchScope::ThisPc];

    pub fn label(self) -> &'static str {
        match self {
            SearchScope::CurrentFolder => tr("Bu klasör"),
            SearchScope::Subfolders => tr("Alt klasörler"),
            SearchScope::ThisPc => tr("Bu bilgisayar"),
        }
    }
}

/// Changed since the start of today, of this week (Monday), of this month or of this year.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SearchDate {
    #[default]
    Any,
    Today,
    ThisWeek,
    ThisMonth,
    ThisYear,
}

impl SearchDate {
    pub const ALL: [SearchDate; 5] = [SearchDate::Any, SearchDate::Today, SearchDate::ThisWeek, SearchDate::ThisMonth, SearchDate::ThisYear];

    pub fn label(self) -> &'static str {
        match self {
            SearchDate::Any => tr("Tümü"),
            SearchDate::Today => tr("Bugün"),
            SearchDate::ThisWeek => tr("Bu hafta"),
            SearchDate::ThisMonth => tr("Bu ay"),
            SearchDate::ThisYear => tr("Bu yıl"),
        }
    }

    /// The word it is in the search text.
    pub fn token(self) -> Option<&'static str> {
        match self {
            SearchDate::Any => None,
            SearchDate::Today => Some("modified:today"),
            SearchDate::ThisWeek => Some("modified:thisweek"),
            SearchDate::ThisMonth => Some("modified:thismonth"),
            SearchDate::ThisYear => Some("modified:thisyear"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SearchKind {
    #[default]
    Any,
    Document,
    Picture,
    Video,
    Audio,
    Archive,
    Folder,
    Executable,
}

// The extensions of each kind: the same as `category_for_ext` in rf-app's `icons.rs`, through which the app's `kind:` goes, so that
// a chip and the typed word find the same files. A change there belongs here too.
const DOCUMENT_EXTS: &[&str] = &[
    "doc", "docx", "odt", "rtf", "udf", "pages", "ppt", "pptx", "key", "odp", "xls", "xlsx", "csv", "ods", "numbers", "pdf", "txt", "md", "log",
    "nfo", "srt", "vtt",
];
const PICTURE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "bmp", "webp", "tif", "tiff", "ico", "heic", "heif", "avif", "svg", "psd", "psb", "pdd", "raw", "cr2", "cr3",
    "nef", "arw", "dng", "jfif", "exr", "jxl", "jxr", "wdp",
];
const VIDEO_EXTS: &[&str] = &[
    "mp4", "mov", "mkv", "avi", "wmv", "webm", "m4v", "mpg", "mpeg", "flv", "mxf", "braw", "r3d", "m2ts", "mts", "3gp", "prproj", "aep", "drp",
];
const AUDIO_EXTS: &[&str] = &["mp3", "wav", "flac", "aac", "ogg", "m4a", "wma", "opus", "aiff", "aif", "mid"];
const ARCHIVE_EXTS: &[&str] = &["zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "zst", "cab", "iso", "img", "vhd", "vhdx"];
const EXECUTABLE_EXTS: &[&str] = &["exe", "msi", "appx", "msix", "dll", "sys", "lnk", "url", "com", "scr"];

impl SearchKind {
    pub const ALL: [SearchKind; 8] = [
        SearchKind::Any,
        SearchKind::Document,
        SearchKind::Picture,
        SearchKind::Video,
        SearchKind::Audio,
        SearchKind::Archive,
        SearchKind::Folder,
        SearchKind::Executable,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SearchKind::Any => tr("Tümü"),
            SearchKind::Document => tr("Belgeler"),
            SearchKind::Picture => tr("Resimler"),
            SearchKind::Video => tr("Videolar"),
            SearchKind::Audio => tr("Müzik"),
            SearchKind::Archive => tr("Arşivler"),
            SearchKind::Folder => tr("Klasörler"),
            SearchKind::Executable => tr("Programlar"),
        }
    }

    pub fn token(self) -> Option<&'static str> {
        match self {
            SearchKind::Any => None,
            SearchKind::Document => Some("kind:document"),
            SearchKind::Picture => Some("kind:picture"),
            SearchKind::Video => Some("kind:video"),
            SearchKind::Audio => Some("kind:music"),
            SearchKind::Archive => Some("kind:archive"),
            SearchKind::Folder => Some("kind:folder"),
            SearchKind::Executable => Some("kind:program"),
        }
    }

    /// The extensions of the files of this kind, lower case; none for `Any` and `Folder`.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            SearchKind::Any | SearchKind::Folder => &[],
            SearchKind::Document => DOCUMENT_EXTS,
            SearchKind::Picture => PICTURE_EXTS,
            SearchKind::Video => VIDEO_EXTS,
            SearchKind::Audio => AUDIO_EXTS,
            SearchKind::Archive => ARCHIVE_EXTS,
            SearchKind::Executable => EXECUTABLE_EXTS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SearchSize {
    #[default]
    Any,
    Empty,
    Tiny,
    Small,
    Medium,
    Large,
    Huge,
    Gigantic,
}

impl SearchSize {
    pub const ALL: [SearchSize; 8] = [
        SearchSize::Any,
        SearchSize::Empty,
        SearchSize::Tiny,
        SearchSize::Small,
        SearchSize::Medium,
        SearchSize::Large,
        SearchSize::Huge,
        SearchSize::Gigantic,
    ];

    /// The column filter's bucket of the same borders.
    pub fn bucket(self) -> Option<SizeBucket> {
        match self {
            SearchSize::Any => None,
            SearchSize::Empty => Some(SizeBucket::Empty),
            SearchSize::Tiny => Some(SizeBucket::Tiny),
            SearchSize::Small => Some(SizeBucket::Small),
            SearchSize::Medium => Some(SizeBucket::Medium),
            SearchSize::Large => Some(SizeBucket::Large),
            SearchSize::Huge => Some(SizeBucket::Huge),
            SearchSize::Gigantic => Some(SizeBucket::Gigantic),
        }
    }

    pub fn label(self) -> &'static str {
        self.bucket().map_or_else(|| tr("Tümü"), SizeBucket::label)
    }

    pub fn token(self) -> Option<&'static str> {
        match self {
            SearchSize::Any => None,
            SearchSize::Empty => Some("size:empty"),
            SearchSize::Tiny => Some("size:tiny"),
            SearchSize::Small => Some("size:small"),
            SearchSize::Medium => Some("size:medium"),
            SearchSize::Large => Some("size:large"),
            SearchSize::Huge => Some("size:huge"),
            SearchSize::Gigantic => Some("size:gigantic"),
        }
    }
}

/// A search text taken apart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StructuredSearch {
    /// The words for the name, quoted phrases with their quotes.
    pub free_text: String,
    pub scope: SearchScope,
    pub date: SearchDate,
    pub kind: SearchKind,
    pub size: SearchSize,
    /// Other `key:value` words (`ext:`, `tag:`, `size:>10MB`, `kind:code`…), as typed.
    pub extra_tokens: Vec<String>,
}

/// "kind" in the languages the app knows it in: the list of rf-app's `search_kinds`.
const KIND_KEYS: [&str; 14] = ["kind", "type", "tür", "tur", "art", "typ", "tipo", "clase", "genre", "soort", "rodzaj", "вид", "тип", "نوع"];

/// The kind a word of `search_kinds` names. `None`: not a kind word. `Some(None)`: a kind with no chip (code, text, spreadsheet, pdf).
fn kind_of(value: &str) -> Option<Option<SearchKind>> {
    let kind = match value {
        "picture" | "pictures" | "image" | "images" | "photo" | "photos" | "pic" | "pics" | "resim" | "resimler" | "fotoğraf" | "fotograf"
        | "görüntü" | "görsel" | "bild" | "bilder" | "foto" | "fotos" | "imagen" | "imagem" | "immagine" | "afbeelding" | "obraz"
        | "изображение" | "фото" | "صورة" | "صور" => SearchKind::Picture,
        "video" | "videos" | "movie" | "movies" | "film" | "filme" | "vídeo" | "видео" | "wideo" | "فيديو" | "أفلام" | "افلام" => SearchKind::Video,
        "music" | "audio" | "song" | "songs" | "sound" | "müzik" | "muzik" | "ses" | "şarkı" | "musik" | "música" | "musica" | "musique"
        | "muziek" | "muzyka" | "музыка" | "صوت" | "صوتيات" | "موسيقى" => SearchKind::Audio,
        "document" | "documents" | "doc" | "docs" | "belge" | "belgeler" | "doküman" | "dokument" | "dokumente" | "documento"
        | "documentos" | "документ" | "مستند" | "مستندات" | "وثيقة" | "وثائق" => SearchKind::Document,
        "archive" | "archives" | "zip" | "compressed" | "arşiv" | "arsiv" | "archiv" | "archivo" | "arquivo" | "архив"
        | "أرشيف" | "ارشيف" | "مضغوط" => SearchKind::Archive,
        "program" | "programs" | "app" | "apps" | "exe" | "uygulama" | "programm" | "programme" | "programa" | "программа"
        | "تطبيق" | "تطبيقات" | "برنامج" | "برامج" => SearchKind::Executable,
        // (Windows' own search knows this one; `search_kinds` has no extensions to give it)
        "folder" | "folders" | "klasör" | "klasor" => SearchKind::Folder,
        "code" | "kod" | "código" | "codigo" | "код" | "كود" | "برمجة" | "شفرة" | "text" | "txt" | "metin" | "texto" | "texte" | "текст"
        | "نص" | "نصوص" | "spreadsheet" | "spreadsheets" | "sheet" | "table" | "tablo" | "tabelle" | "جدول" | "جداول" | "pdf" => return Some(None),
        _ => return None,
    };
    Some(Some(kind))
}

/// What one word of the text is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Word {
    Kind(SearchKind),
    Date(SearchDate),
    Size(SearchSize),
    /// A `key:value` with no chip.
    Operator,
    Text,
}

/// Splits at white space outside double quotes; an unclosed quote runs to the end.
fn words(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut quoted) = (None, false);
    for (i, c) in text.char_indices() {
        if c.is_whitespace() && !quoted {
            if let Some(s) = start.take() {
                out.push(&text[s..i]);
            }
            continue;
        }
        start.get_or_insert(i);
        if c == '"' {
            quoted = !quoted;
        }
    }
    if let Some(s) = start {
        out.push(&text[s..]);
    }
    out
}

/// The key (lower case, without a leading `-`) and the value of a `key:value` word. `None` for a path, an address, a quoted word and
/// a key with nothing after it (still being typed).
fn key_value(word: &str) -> Option<(String, &str)> {
    let (key, value) = word.strip_prefix('-').unwrap_or(word).split_once(':')?;
    let is_key = key.chars().count() >= 2 && key.chars().all(|c| c.is_alphabetic() || c == '.');
    (is_key && !value.is_empty() && !value.starts_with(['\\', '/'])).then(|| (key.to_lowercase(), value))
}

fn value_word(value: &str) -> String {
    value.trim_start_matches('=').chars().filter(|c| *c != '"' && !c.is_whitespace()).flat_map(char::to_lowercase).collect()
}

fn is_date_key(key: &str) -> bool {
    matches!(key, "modified" | "datemodified" | "date")
}

fn classify(word: &str) -> Word {
    let Some((key, value)) = key_value(word) else { return Word::Text };
    // (the text of a regular expression is the name's, whatever it looks like)
    if key == "re" {
        return Word::Text;
    }
    // (a left-out `-kind:video` is not what a chip says)
    if word.starts_with('-') {
        return Word::Operator;
    }
    let value = value_word(value);
    if KIND_KEYS.contains(&key.as_str()) {
        return match kind_of(&value) {
            Some(Some(kind)) => Word::Kind(kind),
            _ => Word::Operator,
        };
    }
    if is_date_key(&key) {
        return match value.as_str() {
            "today" => Word::Date(SearchDate::Today),
            "thisweek" => Word::Date(SearchDate::ThisWeek),
            "thismonth" => Word::Date(SearchDate::ThisMonth),
            "thisyear" => Word::Date(SearchDate::ThisYear),
            _ => Word::Operator,
        };
    }
    if key == "size" {
        return SearchSize::ALL.into_iter().find(|s| s.token().is_some_and(|t| t[5..] == value)).map_or(Word::Operator, Word::Size);
    }
    Word::Operator
}

/// Which chip's subject a typed word is about, with or without a chip value: `size:>10MB` is about size.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Subject {
    Kind,
    Date,
    Size,
}

fn subject(word: &str) -> Option<Subject> {
    let (key, _) = key_value(word)?;
    if KIND_KEYS.contains(&key.as_str()) {
        Some(Subject::Kind)
    } else if is_date_key(&key) {
        Some(Subject::Date)
    } else {
        (key == "size").then_some(Subject::Size)
    }
}

impl StructuredSearch {
    /// Takes `query` apart. Of two chip words of one subject (`size:tiny size:huge`) the last counts, as choosing another chip does.
    /// A word beside an `OR` or after a `NOT` belongs to that expression and stays where it is.
    pub fn parse(query: &str, scope: SearchScope) -> Self {
        let words = words(query);
        let regex = words.iter().any(|w| w.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("re:")));
        let mut out = StructuredSearch { scope, ..Default::default() };
        let mut free: Vec<&str> = Vec::new();
        let mut i = 0;
        while i < words.len() {
            let (word, mut taken) = (words[i], 1);
            let mut kind = classify(word);
            // Windows writes "datemodified:this week" too
            if let (Some((key, value)), Some(next)) = (key_value(word), words.get(i + 1))
                && !word.starts_with('-')
                && is_date_key(&key)
                && value_word(value) == "this"
                && let Word::Date(date) = classify(&format!("{key}:this{next}"))
            {
                (kind, taken) = (Word::Date(date), 2);
            }
            let bound = (i > 0 && matches!(words[i - 1], "NOT" | "OR")) || words.get(i + taken) == Some(&"OR");
            match kind {
                _ if bound => free.extend(&words[i..i + taken]),
                Word::Kind(k) => out.kind = k,
                Word::Date(d) => out.date = d,
                Word::Size(s) => out.size = s,
                // (after a regular expression only `ext:` is taken out by the name filter: the rest keeps its place)
                Word::Operator if !regex || key_value(word).is_some_and(|(k, _)| k == "ext") => {
                    if !out.extra_tokens.iter().any(|t| t.to_lowercase() == word.to_lowercase()) {
                        out.extra_tokens.push(word.to_string());
                    }
                }
                Word::Operator | Word::Text => free.push(word),
            }
            i += taken;
        }
        out.free_text = free.join(" ");
        out
    }

    /// The search text: the name words, the other `key:value` words, then the chips.
    pub fn to_query(&self) -> String {
        let chips = [self.kind.token(), self.date.token(), self.size.token()];
        let mut seen: HashSet<String> = chips.iter().flatten().map(|t| t.to_string()).collect();
        let mut out = words(&self.free_text);
        out.extend(self.extra_tokens.iter().map(String::as_str).filter(|t| seen.insert(t.to_lowercase())));
        out.extend(chips.into_iter().flatten());
        out.join(" ")
    }

    /// What is left for a name search: the text without the chips' words, a quoted phrase without its quotes. `ext:` and the other
    /// `key:value` words are still in it, for [`crate::namefilter`] and the app's `kind:` to read.
    pub fn name_query(&self) -> String {
        let free = words(&self.free_text).into_iter().map(|w| w.strip_prefix('"').and_then(|w| w.strip_suffix('"')).unwrap_or(w));
        free.chain(self.extra_tokens.iter().map(String::as_str)).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
    }

    /// Is a chip set?
    pub fn has_filters(&self) -> bool {
        self.date != SearchDate::Any || self.kind != SearchKind::Any || self.size != SearchSize::Any
    }

    /// Unsets the chips and drops the typed words about their subjects (`size:>10MB`); the name, `ext:` and `tag:` stay.
    pub fn clear_filters(&mut self) {
        self.set_date(SearchDate::Any);
        self.set_kind(SearchKind::Any);
        self.set_size(SearchSize::Any);
    }

    /// Chooses a kind chip. A typed word about the same subject (`kind:code`) gives way: the two would add up.
    pub fn set_kind(&mut self, kind: SearchKind) {
        self.kind = kind;
        self.extra_tokens.retain(|t| subject(t) != Some(Subject::Kind) || t.starts_with('-'));
    }

    pub fn set_date(&mut self, date: SearchDate) {
        self.date = date;
        self.extra_tokens.retain(|t| subject(t) != Some(Subject::Date) || t.starts_with('-'));
    }

    pub fn set_size(&mut self, size: SearchSize) {
        self.size = size;
        self.extra_tokens.retain(|t| subject(t) != Some(Subject::Size) || t.starts_with('-'));
    }

    /// A click on a chip: sets it, or unsets it when it is the one set.
    pub fn toggle_kind(&mut self, kind: SearchKind) {
        self.set_kind(if self.kind == kind { SearchKind::Any } else { kind });
    }

    pub fn toggle_date(&mut self, date: SearchDate) {
        self.set_date(if self.date == date { SearchDate::Any } else { date });
    }

    pub fn toggle_size(&mut self, size: SearchSize) {
        self.set_size(if self.size == size { SearchSize::Any } else { size });
    }

    /// The chips ready for many entries at `now_ms`.
    pub fn matcher(&self, now_ms: i64) -> SearchMatcher {
        let since = (self.date != SearchDate::Any).then(|| {
            let b = DateBounds::new(now_ms);
            match self.date {
                SearchDate::Today => b.today,
                SearchDate::ThisWeek => b.week,
                SearchDate::ThisMonth => b.month,
                SearchDate::ThisYear | SearchDate::Any => b.year,
            }
        });
        SearchMatcher { kind: self.kind, size: self.size.bucket(), since }
    }

    /// Do the chips let `entry` through? The name words and `extra_tokens` are not looked at (see [`name_query`](Self::name_query)).
    pub fn matches_entry(&self, entry: &Entry, now_ms: i64) -> bool {
        self.matcher(now_ms).accepts(entry)
    }
}

/// The chips of a [`StructuredSearch`] with the date border worked out.
#[derive(Debug, Clone, Copy)]
pub struct SearchMatcher {
    kind: SearchKind,
    size: Option<SizeBucket>,
    since: Option<i64>,
}

impl SearchMatcher {
    pub fn accepts(&self, e: &Entry) -> bool {
        let kind = match self.kind {
            SearchKind::Any => true,
            SearchKind::Folder => e.is_dir(),
            kind => !e.is_dir() && kind.extensions().contains(&&*e.ext),
        };
        // (a folder has no size bucket of its own, and an unknown date (0) is in no span)
        kind && self.size.is_none_or(|s| SizeBucket::of(e) == s) && self.since.is_none_or(|t| e.modified_ms != 0 && e.modified_ms >= t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::EntryKind;
    use chrono::{Local, TimeZone};

    fn parse(q: &str) -> StructuredSearch {
        StructuredSearch::parse(q, SearchScope::CurrentFolder)
    }

    fn at(y: i32, m: u32, d: u32, h: u32) -> i64 {
        Local.with_ymd_and_hms(y, m, d, h, 0, 0).earliest().unwrap().timestamp_millis()
    }

    fn file(name: &str, size: u64, modified: i64) -> Entry {
        Entry::new(name, EntryKind::File, size, modified, 0, 0)
    }

    #[test]
    fn chip_words_are_taken_out_and_the_rest_stays() {
        let s = parse(r#"  annual "tax  report"   kind:document size:small modified:thisweek ext:pdf tag:work "#);
        assert_eq!(s.free_text, r#"annual "tax  report""#);
        assert_eq!((s.kind, s.size, s.date), (SearchKind::Document, SearchSize::Small, SearchDate::ThisWeek));
        assert_eq!(s.extra_tokens, ["ext:pdf", "tag:work"]);
        assert_eq!(s.to_query(), r#"annual "tax  report" ext:pdf tag:work kind:document modified:thisweek size:small"#);
        assert!(s.has_filters());
    }

    #[test]
    fn a_query_comes_back_the_same_from_its_own_text() {
        for q in [
            "", "report", r#""my file" x"#, "kind:picture", "a kind:video size:gigantic date:today", "size:>10MB size:<1GB photos", "ext:jpg,png -ext:lnk",
            "kind:code main", "-kind:video x", r"C:\Users\x", "https://a.example", "ext:", "kind:", r#"said "kind:video""#, "modified:2026-01-01",
            r"re:^a.*\d$ ext:pdf tag:x", "kind:picture OR kind:video", "NOT size:tiny", "datemodified:this week",
        ] {
            let once = parse(q);
            let again = parse(&once.to_query());
            assert_eq!(again, once, "{q}");
            assert_eq!(again.to_query(), once.to_query(), "{q}");
        }
    }

    #[test]
    fn other_spellings_are_read_and_written_one_way() {
        for (q, want) in [
            ("Kind:=Photos", "kind:picture"),
            ("tür:resim", "kind:picture"),
            ("type:film", "kind:video"),
            ("kind:audio", "kind:music"),
            ("kind:app", "kind:program"),
            ("kind:folders", "kind:folder"),
            ("datemodified:this week", "modified:thisweek"),
            (r#"date:"this month""#, "modified:thismonth"),
            ("modified:=ThisYear", "modified:thisyear"),
            ("SIZE:Huge", "size:huge"),
        ] {
            assert_eq!(parse(q).to_query(), want, "{q}");
        }
    }

    #[test]
    fn what_has_no_chip_stays_as_typed() {
        for q in [
            "size:>10MB", "modified:yesterday", "kind:code", "kind:nothing", r#""kind:video""#, "next:week", "kind:", "a:b", r"C:\x", "ftp://host/a",
        ] {
            let s = parse(q);
            assert!(!s.has_filters(), "{q}");
            assert_eq!(s.to_query(), q, "{q}");
        }
        // parts of a boolean expression keep their places
        let s = parse("kind:picture OR kind:video");
        assert!(!s.has_filters());
        assert_eq!(s.to_query(), "kind:picture OR kind:video");
        assert_eq!(parse("x NOT kind:video y").to_query(), "x NOT kind:video y");
        // a left-out date is not the chip's
        assert!(!parse("-modified:this week").has_filters() && !parse("-size:tiny").has_filters());
        // a regular expression is left in one piece
        assert_eq!(parse("re:a tag:b c kind:video").free_text, "re:a tag:b c");
    }

    #[test]
    fn the_last_of_two_chip_words_counts_and_none_is_doubled() {
        let s = parse("size:tiny x size:huge kind:video kind:video");
        assert_eq!((s.size, s.kind), (SearchSize::Huge, SearchKind::Video));
        assert_eq!(s.to_query(), "x kind:video size:huge");
        let s = StructuredSearch { extra_tokens: vec!["ext:a".into(), "EXT:A".into(), "kind:video".into()], kind: SearchKind::Video, ..Default::default() };
        assert_eq!(s.to_query(), "ext:a kind:video");
    }

    #[test]
    fn chips_are_toggled_on_and_off() {
        let mut s = parse("cat ext:png kind:code size:>10MB");
        s.toggle_kind(SearchKind::Picture);
        assert_eq!(s.to_query(), "cat ext:png size:>10MB kind:picture", "kind:code gives way to the chip");
        s.toggle_size(SearchSize::Large);
        assert_eq!(s.to_query(), "cat ext:png kind:picture size:large");
        s.toggle_date(SearchDate::Today);
        s.toggle_kind(SearchKind::Video);
        assert_eq!(s.to_query(), "cat ext:png kind:video modified:today size:large");
        s.toggle_kind(SearchKind::Video);
        s.toggle_size(SearchSize::Large);
        s.toggle_date(SearchDate::Today);
        assert!(!s.has_filters());
        assert_eq!(s.to_query(), "cat ext:png");

        let mut s = parse("cat tag:x modified:yesterday size:>1KB kind:picture");
        s.clear_filters();
        assert_eq!(s.to_query(), "cat tag:x");
    }

    #[test]
    fn a_chip_set_on_a_boolean_expression_is_read_back() {
        let mut s = parse("a OR b");
        s.set_kind(SearchKind::Video);
        assert_eq!(parse(&s.to_query()).kind, SearchKind::Video);
    }

    #[test]
    fn the_name_search_gets_the_text_without_the_chips() {
        let s = parse(r#""my file" draft ext:pdf kind:video size:tiny"#);
        assert_eq!(s.name_query(), "my file draft ext:pdf");
        let f = crate::namefilter::parse(&s.name_query());
        assert_eq!((f.name.as_str(), f.exts.as_slice()), ("my file draft", &["pdf".to_string()][..]));
        assert_eq!(parse("kind:video").name_query(), "");
    }

    #[test]
    fn scope_is_kept() {
        assert_eq!(StructuredSearch::parse("x", SearchScope::ThisPc).scope, SearchScope::ThisPc);
    }

    #[test]
    fn entries_are_tested_by_kind_size_and_date() {
        // Thursday 17 December 2026
        let now = at(2026, 12, 17, 15);
        let photo = file("IMG.JPG", 2 * 1024 * 1024, at(2026, 12, 15, 9));
        let folder = Entry::new("pics.jpg", EntryKind::Dir, 0, at(2026, 12, 17, 9), 0, 0);
        let ok = |q: &str, e: &Entry| parse(q).matches_entry(e, now);
        assert!(ok("", &photo) && ok("", &folder) && ok("nothing like the name", &photo), "the name is not the chips' business");
        assert!(ok("kind:picture", &photo) && !ok("kind:picture", &folder) && !ok("kind:video", &photo));
        assert!(ok("kind:folder", &folder) && !ok("kind:folder", &photo));
        assert!(ok("size:medium", &photo) && !ok("size:small", &photo) && !ok("size:empty", &folder));
        assert!(ok("modified:thisweek", &photo) && !ok("modified:today", &photo) && ok("modified:today", &folder));
        assert!(ok("modified:thismonth", &photo) && ok("modified:thisyear", &photo));
        assert!(ok("kind:picture size:medium modified:thisweek", &photo));
        assert!(!ok("kind:picture size:medium modified:today", &photo));
        assert!(!ok("modified:thisyear", &file("a", 1, 0)), "unknown date");
        assert!(!ok("modified:thisyear", &file("a", 1, at(2025, 12, 31, 23))));
        assert!(ok("modified:today", &file("a", 1, at(2027, 6, 1, 0))), "dated later than now");
        for name in ["a.pdf", "a.docx", "a.xlsx", "a.txt"] {
            assert!(ok("kind:document", &file(name, 1, 1)), "{name}");
        }
        assert!(ok("size:empty", &file("e", 0, 1)) && ok("size:gigantic", &file("g", 5 << 30, 1)));
    }

    #[test]
    fn every_chip_word_reads_back_as_its_chip() {
        for k in SearchKind::ALL {
            assert_eq!(parse(k.token().unwrap_or("")).kind, k);
        }
        for d in SearchDate::ALL {
            assert_eq!(parse(d.token().unwrap_or("")).date, d);
        }
        for s in SearchSize::ALL {
            assert_eq!(parse(s.token().unwrap_or("")).size, s);
        }
        for k in SearchKind::ALL {
            assert_eq!(k.extensions().is_empty(), matches!(k, SearchKind::Any | SearchKind::Folder), "{k:?}");
        }
    }
}
