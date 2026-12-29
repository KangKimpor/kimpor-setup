//! What the address field offers while a path is typed, and what Tab puts in it: the pure rules.
//!
//! `%…` offers environment variables, `shell:…` Explorer's special folders, anything else the folders of the typed parent and the
//! places visited before. Nothing here reads the disk, the environment or the history: the caller hands them in, so the rules are
//! the same on every platform and testable.

use std::collections::HashSet;

use crate::addrcmd::expand_vars;
use crate::entry::fold_case;
use crate::history::redact_credentials;
use crate::sort::natural_cmp;
use crate::tr::tr;

/// The variables offered first, in this order (and by name alone when no environment is handed in).
pub const STANDARD_ENV_VARS: [&str; 12] = [
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "TEMP",
    "WINDIR",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMDATA",
    "PUBLIC",
    "SYSTEMROOT",
    "HOMEDRIVE",
    "ONEDRIVE",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SuggestionKind {
    Folder,
    EnvVar,
    ShellPlace,
    RecentFolder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// The row's text.
    pub display: String,
    /// What the field holds once the row is taken.
    pub insert_text: String,
    /// The second, quieter text: where a variable or a visited folder leads, what a `shell:` place is.
    pub subtitle: Option<String>,
    pub kind: SuggestionKind,
}

/// What [`complete`] chooses from.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sources<'a> {
    /// The environment as (name, value).
    pub env: &'a [(String, String)],
    /// Visited and pinned folders, the most recent first.
    pub recent: &'a [String],
    /// The names of the folders in [`listing_dir`], or in the open folder for a bare name.
    pub folders: &'a [String],
}

/// Explorer's special folders by their `shell:` names, with what each is.
fn shell_places() -> [(&'static str, &'static str); 19] {
    [
        ("MyComputerFolder", tr("Bu bilgisayar")),
        ("Downloads", tr("İndirilenler")),
        ("Documents", tr("Belgeler")),
        ("Desktop", tr("Masaüstü")),
        ("Pictures", tr("Resimler")),
        ("Music", tr("Müzik")),
        ("Videos", tr("Videolar")),
        ("Gallery", tr("Galeri")),
        ("RecycleBinFolder", tr("Geri Dönüşüm Kutusu")),
        ("Startup", tr("Başlangıçta açılan programlar")),
        ("Common Startup", tr("Tüm kullanıcılar için başlangıçta açılan programlar")),
        ("AppsFolder", tr("Uygulamalar")),
        ("SendTo", tr("Gönder")),
        ("AppData", tr("Uygulama verileri (dolaşan)")),
        ("Local AppData", tr("Uygulama verileri (yerel)")),
        ("Profile", tr("Kullanıcı")),
        ("Quick Access", tr("Hızlı erişim")),
        ("NetworkPlacesFolder", tr("Ağ")),
        ("ControlPanelFolder", tr("Denetim Masası")),
    ]
}

/// The typed text without leading blanks and the quotes a pasted path comes in.
fn typed_text(input: &str) -> &str {
    let t = input.trim_start();
    match t.strip_prefix('"') {
        Some(rest) => rest.strip_suffix('"').unwrap_or(rest),
        None => t,
    }
}

/// A Unix path: names differ by case there, and `\` may be part of one. (`//server` is a share.)
fn is_posix(path: &str) -> bool {
    (path.starts_with('/') && !path.starts_with("//")) || path.starts_with("~/")
}

fn is_bare_drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn has_drive(path: &str) -> bool {
    path.len() >= 2 && is_bare_drive(path.get(..2).unwrap_or(""))
}

fn is_shell(path: &str) -> bool {
    path.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("shell:"))
}

fn same_char(a: char, b: char, ignore_case: bool) -> bool {
    a == b || (ignore_case && a.to_lowercase().eq(b.to_lowercase()))
}

/// How many characters at the start of `a` and `b` are the same.
fn common_chars(a: &str, b: &str, ignore_case: bool) -> usize {
    a.chars().zip(b.chars()).take_while(|&(x, y)| same_char(x, y, ignore_case)).count()
}

fn starts_with(text: &str, prefix: &str, ignore_case: bool) -> bool {
    common_chars(text, prefix, ignore_case) == prefix.chars().count()
}

/// The separator a path goes on with: `\` for drives, shares, `shell:` and `%VAR%`, `/` for Unix paths and addresses.
pub fn separator_for(path: &str) -> char {
    let windows = has_drive(path) || path.starts_with("\\\\") || (cfg!(windows) && path.starts_with("//")) || is_shell(path) || path.starts_with('%');
    if path.contains("://") || is_posix(path) {
        '/'
    } else if windows || path.contains('\\') {
        '\\'
    } else if path.contains('/') {
        '/'
    } else {
        std::path::MAIN_SEPARATOR
    }
}

/// `path` ending in its separator: `C:` → `C:\`, `/home` → `/home/`.
pub fn with_trailing_separator(path: &str) -> String {
    let sep = separator_for(path);
    // (a `\` at the end of a Unix name is part of the name)
    if path.ends_with('/') || (path.ends_with('\\') && !is_posix(path)) { path.to_string() } else { format!("{path}{sep}") }
}

/// The typed text as the parent folder (with its separator) and the name being typed. `C:` is the drive's root with no name yet.
pub fn split_input(input: &str) -> (String, String) {
    let t = typed_text(input);
    if is_bare_drive(t) {
        return (format!("{t}\\"), String::new());
    }
    let cut = if is_posix(t) { t.rfind('/') } else { t.rfind(['\\', '/']) };
    match cut {
        Some(i) => (t[..=i].to_string(), t[i + 1..].to_string()),
        None => (String::new(), t.to_string()),
    }
}

/// The folder whose subfolders the caller should list for [`Sources::folders`], its variables filled in. `None`: the typed text
/// names no parent (a bare name is looked for in the open folder).
pub fn listing_dir(input: &str, env: &[(String, String)]) -> Option<String> {
    let (parent, _) = split_input(input);
    (!parent.is_empty() && parent != "\\\\" && !parent.ends_with("://")).then(|| expand_env(&parent, env))
}

fn env_value<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let name = name.to_lowercase();
    env.iter().find(|(k, v)| k.to_lowercase() == name && !v.is_empty()).map(|(_, v)| v.as_str())
}

/// `%NAME%` filled in from `env`, without regard to case; unknown names stay.
pub fn expand_env(text: &str, env: &[(String, String)]) -> String {
    expand_vars(text, &|name| env_value(env, name).map(str::to_string))
}

/// The variables that begin like the text after `%`. Only those `env` has are offered, the standard ones first; with no environment
/// at all, the standard names.
pub fn env_suggestions(input: &str, env: &[(String, String)]) -> Vec<Suggestion> {
    let Some(rest) = typed_text(input).strip_prefix('%') else { return Vec::new() };
    // `%temp%` is the whole name; `%temp%\x` is a path by now
    let (typed, whole) = match rest.split_once('%') {
        Some((name, "")) => (name, true),
        Some(_) => return Vec::new(),
        None => (rest, false),
    };
    if typed.contains(['\\', '/']) {
        return Vec::new();
    }
    let typed = typed.to_lowercase();
    let mut names: Vec<&str> = STANDARD_ENV_VARS.iter().copied().filter(|n| env.is_empty() || env_value(env, n).is_some()).collect();
    let mut others: Vec<&str> = env
        .iter()
        .filter(|(k, v)| !v.is_empty() && !k.is_empty() && !k.starts_with('=') && !STANDARD_ENV_VARS.iter().any(|s| s.eq_ignore_ascii_case(k)))
        .map(|(k, _)| k.as_str())
        .collect();
    others.sort_by(|a, b| natural_cmp(&a.to_lowercase(), &b.to_lowercase()));
    names.append(&mut others);
    names
        .into_iter()
        .filter(|n| {
            let n = n.to_lowercase();
            if whole { n == typed } else { n.starts_with(&typed) }
        })
        .map(|n| Suggestion {
            display: format!("%{n}%"),
            insert_text: format!("%{n}%"),
            subtitle: env_value(env, n).map(str::to_string),
            kind: SuggestionKind::EnvVar,
        })
        .collect()
}

/// The `shell:` places that match what follows the colon: names that begin with it first, then names that hold it.
pub fn shell_suggestions(input: &str) -> Vec<Suggestion> {
    let t = typed_text(input);
    if !is_shell(t) || t.contains(['\\', '/']) {
        return Vec::new();
    }
    let typed = t[6..].to_lowercase();
    let mut found: Vec<(u8, &str, &str)> = shell_places()
        .into_iter()
        .filter_map(|(name, what)| {
            let lower = name.to_lowercase();
            let rank = if lower.starts_with(&typed) { 0 } else if lower.contains(&typed) { 1 } else { return None };
            Some((rank, name, what))
        })
        .collect();
    found.sort_by_key(|f| f.0);
    found
        .into_iter()
        .map(|(_, name, what)| Suggestion {
            display: format!("shell:{name}"),
            insert_text: format!("shell:{name}"),
            subtitle: Some(what.to_string()),
            kind: SuggestionKind::ShellPlace,
        })
        .collect()
}

/// The text two spellings of one folder share: folded, one kind of separator, none at the end.
fn folder_key(path: &str) -> String {
    let mut key = fold_case(path);
    if !is_posix(path) {
        key = key.replace('/', "\\");
    }
    let trimmed = key.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() { key } else { trimmed.to_string() }
}

/// The visited folders the typed text fits, `history` the most recent first. Those whose path or name begins with it come before
/// those that merely hold it, each group keeping the order of `history`. After a separator only folders under that one fit.
pub fn recent_suggestions<S: AsRef<str>>(input: &str, history: &[S]) -> Vec<Suggestion> {
    let t = typed_text(input);
    let under = t.ends_with(['\\', '/']);
    let mut typed = fold_case(t);
    if !is_posix(t) {
        typed = typed.replace('/', "\\");
    }
    let mut seen = HashSet::new();
    let mut found: Vec<(u8, Suggestion)> = Vec::new();
    for path in history {
        // (redacted first: a password is neither shown nor searched)
        let shown = redact_credentials(path.as_ref());
        let key = folder_key(&shown);
        if key.is_empty() {
            continue;
        }
        let name_key = key.rsplit(['\\', '/']).next().unwrap_or(&key);
        let rank = if key.starts_with(&typed) || name_key.starts_with(&typed) {
            0
        } else if !under && key.contains(&typed) {
            1
        } else {
            continue;
        };
        if !seen.insert(key) {
            continue;
        }
        let name = shown.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().filter(|n| !n.is_empty()).unwrap_or(&shown).to_string();
        found.push((rank, Suggestion { display: name, insert_text: shown.clone(), subtitle: Some(shown), kind: SuggestionKind::RecentFolder }));
    }
    found.sort_by_key(|f| f.0);
    found.into_iter().map(|f| f.1).collect()
}

/// The subfolders of the typed parent whose names begin with the typed name, in the file list's order.
pub fn folder_suggestions<S: AsRef<str>>(input: &str, folders: &[S]) -> Vec<Suggestion> {
    let (parent, partial) = split_input(input);
    let ignore_case = !is_posix(typed_text(input));
    let mut names: Vec<&str> = folders.iter().map(AsRef::as_ref).filter(|n| !n.is_empty() && starts_with(n, &partial, ignore_case)).collect();
    names.sort_by(|a, b| natural_cmp(a, b));
    names
        .into_iter()
        .map(|n| Suggestion { display: n.to_string(), insert_text: format!("{parent}{n}"), subtitle: None, kind: SuggestionKind::Folder })
        .collect()
}

/// The rows under the field for `input`, at most `limit`. After a separator or a drive the folders there come first and visited ones
/// follow; for a bare word it is the other way round. An empty field lists the visited folders.
pub fn complete(input: &str, sources: &Sources, limit: usize) -> Vec<Suggestion> {
    let t = typed_text(input);
    let mut out = if t.starts_with('%') && !t.contains(['\\', '/']) {
        env_suggestions(t, sources.env)
    } else if is_shell(t) && !t.contains(['\\', '/']) {
        shell_suggestions(t)
    } else {
        let recent = recent_suggestions(&expand_env(t, sources.env), sources.recent);
        if t.is_empty() {
            recent
        } else {
            let folders = folder_suggestions(t, sources.folders);
            let (mut first, second) = if t.contains(['\\', '/']) || has_drive(t) { (folders, recent) } else { (recent, folders) };
            first.extend(second);
            let mut seen = HashSet::new();
            // (`%TEMP%\x` among the folders and the visited `C:\…\Temp\x` are one)
            first.retain(|s| seen.insert(folder_key(&expand_env(&s.insert_text, sources.env))));
            first
        }
    };
    out.truncate(limit);
    out
}

/// The longest text every suggestion's `insert_text` begins with, spelled as the first one has it; case does not count, except in
/// Unix paths. `None` when they share nothing.
pub fn longest_common_prefix(suggestions: &[Suggestion]) -> Option<String> {
    let first = suggestions.first()?.insert_text.as_str();
    let ignore_case = !is_posix(first);
    let shared = suggestions[1..].iter().map(|s| common_chars(first, &s.insert_text, ignore_case)).fold(first.chars().count(), usize::min);
    (shared > 0).then(|| first.chars().take(shared).collect())
}

/// What Tab puts in the field, or `None` to leave it. A single fitting row is taken whole, a folder with its separator so that the
/// next Tab goes into it; several are completed as far as they agree. Rows that do not go on from the typed text (found in the middle
/// of a path) count only when there is nothing else.
pub fn tab_complete(input: &str, suggestions: &[Suggestion]) -> Option<String> {
    let typed = typed_text(input);
    if typed.is_empty() {
        return None;
    }
    let ignore_case = !is_posix(typed);
    let going_on: Vec<Suggestion> = suggestions.iter().filter(|s| starts_with(&s.insert_text, typed, ignore_case)).cloned().collect();
    let only = match (going_on.as_slice(), suggestions) {
        ([one], _) | ([], [one]) => one,
        _ => {
            let prefix = longest_common_prefix(&going_on)?;
            if prefix.chars().count() <= typed.chars().count() {
                return None;
            }
            return Some(if is_bare_drive(&prefix) { with_trailing_separator(&prefix) } else { prefix });
        }
    };
    let text = &only.insert_text;
    Some(match only.kind {
        SuggestionKind::Folder | SuggestionKind::RecentFolder => with_trailing_separator(text),
        _ if is_bare_drive(text) => with_trailing_separator(text),
        _ => text.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Vec<(String, String)> {
        [
            ("AppData", r"C:\Users\ada\AppData\Roaming"),
            ("LOCALAPPDATA", r"C:\Users\ada\AppData\Local"),
            ("USERPROFILE", r"C:\Users\ada"),
            ("USERNAME", "ada"),
            ("APP10", "b"),
            ("APP2", "a"),
            ("EMPTY", ""),
            ("=C:", r"C:\"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .to_vec()
    }

    fn inserts(s: &[Suggestion]) -> Vec<&str> {
        s.iter().map(|s| s.insert_text.as_str()).collect()
    }

    fn strings(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    fn row(text: &str, kind: SuggestionKind) -> Suggestion {
        Suggestion { display: text.into(), insert_text: text.into(), subtitle: None, kind }
    }

    #[test]
    fn variables_are_found_without_case_and_show_where_they_lead() {
        let e = env();
        let s = env_suggestions("%ap", &e);
        assert_eq!(inserts(&s), ["%APPDATA%", "%APP2%", "%APP10%"], "standard first, the rest in natural order");
        assert_eq!(s[0].subtitle.as_deref(), Some(r"C:\Users\ada\AppData\Roaming"));
        assert_eq!(s[0].kind, SuggestionKind::EnvVar);
        assert_eq!(inserts(&env_suggestions("%Local", &e)), ["%LOCALAPPDATA%"]);
        assert_eq!(inserts(&env_suggestions("%user", &e)), ["%USERPROFILE%", "%USERNAME%"]);
        assert_eq!(inserts(&env_suggestions("\"%userprofile%", &e)), ["%USERPROFILE%"]);
        assert_eq!(env_suggestions("%", &e).len(), 6, "no empty and no hidden ones");
        for none in ["%one", "%empty", "%nope", r"%appdata%\x", "%appdata%x", r"%app\x", "app", ""] {
            assert!(env_suggestions(none, &e).is_empty(), "{none}");
        }
    }

    #[test]
    fn without_an_environment_the_standard_names_are_offered() {
        let s = env_suggestions("%program", &[]);
        assert_eq!(inserts(&s), ["%PROGRAMFILES%", "%PROGRAMFILES(X86)%", "%PROGRAMDATA%"]);
        assert!(s.iter().all(|s| s.subtitle.is_none()));
        assert_eq!(env_suggestions("%", &[]).len(), STANDARD_ENV_VARS.len());
    }

    #[test]
    fn variables_are_filled_in() {
        assert_eq!(expand_env(r"%userprofile%\Desktop %nope%", &env()), r"C:\Users\ada\Desktop %nope%");
        assert_eq!(listing_dir(r"%APPDATA%\Mi", &env()).as_deref(), Some(r"C:\Users\ada\AppData\Roaming\"));
    }

    #[test]
    fn shell_places_by_prefix_then_by_part() {
        assert_eq!(inserts(&shell_suggestions("shell:dow")), ["shell:Downloads"]);
        assert_eq!(inserts(&shell_suggestions("SHELL:Do")), ["shell:Downloads", "shell:Documents"]);
        assert_eq!(inserts(&shell_suggestions("shell:appdata")), ["shell:AppData", "shell:Local AppData"]);
        assert_eq!(inserts(&shell_suggestions("shell:common s")), ["shell:Common Startup"]);
        assert_eq!(inserts(&shell_suggestions("shell:startup")), ["shell:Startup", "shell:Common Startup"]);
        let all = shell_suggestions("shell:");
        assert_eq!(all.len(), 19);
        assert!(all.iter().all(|s| s.kind == SuggestionKind::ShellPlace && s.subtitle.is_some() && s.display == s.insert_text));
        for none in ["shell", "shel:", "shell:zzz", r"shell:Downloads\a", r"C:\shell:"] {
            assert!(shell_suggestions(none).is_empty(), "{none}");
        }
    }

    #[test]
    fn typed_text_is_split_at_the_last_separator() {
        let split = |s: &str| {
            let (a, b) = split_input(s);
            format!("{a}|{b}")
        };
        assert_eq!(split("C:"), r"C:\|");
        assert_eq!(split(r"C:\"), r"C:\|");
        assert_eq!(split(r"C:\Users\ad"), r"C:\Users\|ad");
        assert_eq!(split("C:/Users/ad"), "C:/Users/|ad");
        assert_eq!(split(r"\\nas"), r"\\|nas");
        assert_eq!(split(r"\\nas\"), r"\\nas\|");
        assert_eq!(split(r"\\nas\med"), r"\\nas\|med");
        assert_eq!(split("/home/me/a\\b"), "/home/me/|a\\b", "a backslash is part of a Unix name");
        assert_eq!(split("name"), "|name");
        assert_eq!(split(""), "|");
        assert_eq!(listing_dir("name", &[]), None);
        assert_eq!(listing_dir(r"\\nas", &[]), None, "servers are not listed here");
        assert_eq!(listing_dir("ftp://host", &[]), None);
        assert_eq!(listing_dir("c:", &[]).as_deref(), Some(r"c:\"));
        assert_eq!(listing_dir(r"\\server\share", &[]).as_deref(), Some(r"\\server\"));
    }

    #[test]
    fn separators_follow_the_kind_of_path() {
        for (path, sep) in [
            ("C:", '\\'), ("C:/Users", '\\'), (r"C:\Users", '\\'), (r"\\server\share", '\\'), ("shell:Downloads", '\\'), ("%TEMP%", '\\'),
            ("/", '/'), ("/home/me", '/'), ("/tmp/a\\b", '/'), ("~/x", '/'), ("ftp://host", '/'), ("a/b", '/'), (r"a\b", '\\'),
            ("name", std::path::MAIN_SEPARATOR),
        ] {
            assert_eq!(separator_for(path), sep, "{path}");
        }
        assert_eq!(with_trailing_separator("C:"), r"C:\");
        assert_eq!(with_trailing_separator(r"C:\"), r"C:\");
        assert_eq!(with_trailing_separator(r"\\server\share"), r"\\server\share\");
        assert_eq!(with_trailing_separator("/"), "/");
        assert_eq!(with_trailing_separator("/home"), "/home/");
        assert_eq!(with_trailing_separator("/tmp/a\\"), "/tmp/a\\/");
    }

    #[test]
    fn visited_folders_rank_beginnings_before_parts_and_keep_their_order() {
        let history = strings(&[r"D:\Old Projects", r"C:\Work\Projects", r"C:\Projects\a", r"C:\work\projects\", r"C:\Music", r"E:\proj"]);
        let s = recent_suggestions("proj", &history);
        // names that begin with it, in history order; then those that only hold it. The second spelling of one folder is dropped.
        assert_eq!(inserts(&s), [r"C:\Work\Projects", r"E:\proj", r"D:\Old Projects", r"C:\Projects\a"]);
        assert_eq!((s[0].display.as_str(), s[0].subtitle.as_deref(), s[0].kind), ("Projects", Some(r"C:\Work\Projects"), SuggestionKind::RecentFolder));
        assert_eq!(inserts(&recent_suggestions("c:/work", &history)), [r"C:\Work\Projects"]);
        assert_eq!(inserts(&recent_suggestions(r"C:\Work\", &history)), [r"C:\Work\Projects"]);
        assert!(recent_suggestions(r"C:\Music\", &history).is_empty(), "nothing under it, and itself is where the text already is");
        assert_eq!(recent_suggestions("", &history).len(), 5);
        assert!(recent_suggestions("zzz", &history).is_empty());
    }

    #[test]
    fn roots_shares_and_addresses_in_the_history() {
        let history = strings(&[r"C:\", r"\\nas\media", "/", "ftp://ada:secret@host/pub", ""]);
        let s = recent_suggestions("", &history);
        assert_eq!(s.iter().map(|s| s.display.as_str()).collect::<Vec<_>>(), ["C:", "media", "/", "pub"]);
        assert_eq!(s[3].insert_text, "ftp://ada@host/pub", "a password is not put on screen");
        assert_eq!(inserts(&recent_suggestions("c:", &history)), [r"C:\"]);
        assert_eq!(inserts(&recent_suggestions(r"\\NAS\", &history)), [r"\\nas\media"]);
        assert_eq!(inserts(&recent_suggestions("med", &history)), [r"\\nas\media"]);
    }

    #[test]
    fn folders_of_the_typed_parent() {
        let names = strings(&["Users", "usr10", "usr2", "Windows", ""]);
        assert_eq!(inserts(&folder_suggestions(r"C:\us", &names)), [r"C:\Users", r"C:\usr2", r"C:\usr10"]);
        assert_eq!(inserts(&folder_suggestions("C:", &names)).len(), 4);
        assert_eq!(inserts(&folder_suggestions("/us", &names)), ["/usr2", "/usr10"], "case counts on Unix");
    }

    #[test]
    fn the_common_beginning_keeps_the_first_spelling() {
        let lcp = |s: &[&str]| longest_common_prefix(&s.iter().map(|s| row(s, SuggestionKind::Folder)).collect::<Vec<_>>());
        assert_eq!(lcp(&[r"C:\Program Files", r"c:\programdata"]).as_deref(), Some(r"C:\Program"));
        assert_eq!(lcp(&[r"\\nas\Media", r"\\NAS\meta"]).as_deref(), Some(r"\\nas\Me"));
        assert_eq!(lcp(&["/home/Ab", "/home/ab"]).as_deref(), Some("/home/"));
        assert_eq!(lcp(&["Çalışma", "çay"]).as_deref(), Some("Ça"));
        assert_eq!(lcp(&["one"]).as_deref(), Some("one"));
        assert_eq!(lcp(&["a", "b"]), None);
        assert_eq!(lcp(&[]), None);
    }

    #[test]
    fn tab_takes_one_row_whole_and_several_as_far_as_they_agree() {
        use SuggestionKind::*;
        let folders = |s: &[&str]| s.iter().map(|s| row(s, Folder)).collect::<Vec<_>>();
        assert_eq!(tab_complete(r"c:\us", &folders(&[r"c:\Users"])).as_deref(), Some(r"c:\Users\"));
        assert_eq!(tab_complete("/us", &folders(&["/usr"])).as_deref(), Some("/usr/"));
        assert_eq!(tab_complete(r"c:\p", &folders(&[r"c:\Program Files", r"c:\ProgramData"])).as_deref(), Some(r"c:\Program"));
        assert_eq!(tab_complete(r"c:\Program", &folders(&[r"c:\Program Files", r"c:\ProgramData"])), None, "nothing more in common");
        assert_eq!(tab_complete("c", &folders(&[r"C:\a", r"C:\b"])).as_deref(), Some(r"C:\"));
        assert_eq!(tab_complete("c", &[row("C:", ShellPlace)]).as_deref(), Some(r"C:\"));
        assert_eq!(tab_complete("%ap", &env_suggestions("%appd", &env())).as_deref(), Some("%APPDATA%"));
        assert_eq!(tab_complete("shell:dow", &shell_suggestions("shell:dow")).as_deref(), Some("shell:Downloads"));
        // a row found by a part of its path: taken when it is the only one, never mixed into a common beginning
        assert_eq!(tab_complete("proj", &[row(r"C:\Work\Projects", RecentFolder)]).as_deref(), Some(r"C:\Work\Projects\"));
        assert_eq!(tab_complete("proj", &[row(r"C:\a\proj1", RecentFolder), row(r"C:\b\proj2", RecentFolder)]), None);
        let mixed = [row(r"C:\Users", Folder), row(r"D:\c:\u", RecentFolder)];
        assert_eq!(tab_complete(r"C:\U", &mixed).as_deref(), Some(r"C:\Users\"));
        assert_eq!(tab_complete("", &folders(&["a"])), None);
        assert_eq!(tab_complete("x", &[]), None);
    }

    #[test]
    fn the_field_chooses_the_source_by_what_is_typed() {
        let env = env();
        let recent = strings(&[r"D:\Photos", r"C:\Users\ada\AppData\Roaming\Mine", r"C:\Users\ada"]);
        let folders = strings(&["Photos", "Mine", "Public"]);
        let src = Sources { env: &env, recent: &recent, folders: &folders };
        assert!(complete("%app", &src, 10).iter().all(|s| s.kind == SuggestionKind::EnvVar));
        assert!(complete("shell:d", &src, 10).iter().all(|s| s.kind == SuggestionKind::ShellPlace));
        // a bare word: visited first, then the open folder's own
        assert_eq!(inserts(&complete("ph", &src, 10)), [r"D:\Photos", "Photos"]);
        // after a separator: the folders there first; a visited one that is the same is not listed twice
        let s = complete(r"%APPDATA%\Mi", &src, 10);
        assert_eq!(inserts(&s), [r"%APPDATA%\Mine"]);
        let s = complete(r"C:\Users\", &Sources { recent: &recent, folders: &strings(&["ada"]), env: &env }, 10);
        assert_eq!(s[0].insert_text, r"C:\Users\ada");
        assert_eq!(s.iter().filter(|s| s.insert_text == r"C:\Users\ada").count(), 1);
        assert_eq!(inserts(&complete("", &src, 2)), [r"D:\Photos", r"C:\Users\ada\AppData\Roaming\Mine"]);
        assert!(complete("zzz", &Sources::default(), 10).is_empty());
    }
}
