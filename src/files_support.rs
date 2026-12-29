//! Pure helpers for the Dock's Files integration.

use std::time::{Duration, Instant};

pub const THIS_PC: &str = "shell:MyComputerFolder";
pub const NEW_WINDOW: &str = "--new-window";
pub const WIN_SETTINGS: &str = "--settings=windows/explorer";

pub fn refresh_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|last| now.duration_since(last) >= Duration::from_secs(30))
}

pub fn command_program(command: &str) -> Option<&str> {
    let command = command.trim();
    if let Some(quoted) = command.strip_prefix('"') {
        quoted.split_once('"').map(|(program, _)| program).filter(|program| !program.is_empty())
    } else {
        command.split_whitespace().next()
    }
}

pub fn search_uri(query: &str, home: Option<&str>) -> String {
    let mut uri = format!("search-ms:query={}", escape(query));
    if let Some(home) = home {
        uri.push_str("&crumb=location:");
        uri.push_str(&escape(home));
    }
    uri
}

pub fn escape(s: &str) -> String {
    use std::fmt::Write;
    let mut escaped = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            escaped.push(b as char);
        } else {
            let _ = write!(escaped, "%{b:02X}");
        }
    }
    escaped
}

/// Reads the top-level string array written by Files. Skip other TOML values without treating
/// their comments, quoted text, or nested keys as settings of their own.
pub fn pinned_folders(input: &str) -> Option<Vec<String>> {
    let mut s = input.trim_start_matches('\u{feff}');
    loop {
        s = trivia(s);
        if s.starts_with('[') {
            return None; // from here on, keys belong to a table
        }
        let key = if s.starts_with(['"', '\'']) {
            string(&mut s)?
        } else {
            let n = s.find(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-').unwrap_or(s.len());
            let (key, rest) = s.split_at(n);
            s = rest;
            key.to_owned()
        };
        if key == "pinned" && s.trim_start_matches([' ', '\t']).starts_with('=') {
            let mut array = s.trim_start_matches([' ', '\t']).strip_prefix('=')?.trim_start_matches([' ', '\t']).strip_prefix('[')?;
            let mut pins = Vec::new();
            loop {
                array = trivia(array);
                if let Some(end) = array.strip_prefix(']') {
                    let end = end.trim_start_matches([' ', '\t']);
                    return (end.is_empty() || end.starts_with(['#', '\r', '\n'])).then_some(pins);
                }
                pins.push(string(&mut array)?);
                array = trivia(array);
                match array.strip_prefix(',') {
                    Some(rest) => array = rest,
                    None if array.starts_with(']') => {}
                    None => return None,
                }
            }
        }
        s = next_line(s)?;
    }
}

fn trivia(s: &str) -> &str {
    let mut s = s.trim_start();
    while s.starts_with('#') {
        s = s.find('\n').map_or("", |i| s[i + 1..].trim_start());
    }
    s
}

fn next_line(mut s: &str) -> Option<&str> {
    let mut depth = 0usize;
    while let Some(c) = s.chars().next() {
        match c {
            '"' | '\'' => { string(&mut s)?; }
            '#' => s = &s[s.find('\n')?..],
            '\n' if depth == 0 => return Some(&s[1..]),
            _ => {
                match c {
                    '[' | '{' => depth += 1,
                    ']' | '}' => depth = depth.checked_sub(1)?,
                    _ => {}
                }
                s = &s[c.len_utf8()..];
            }
        }
    }
    None
}

fn string(s: &mut &str) -> Option<String> {
    let quote = s.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let multiline = s.as_bytes().get(..3).is_some_and(|prefix| prefix.iter().all(|b| *b == quote as u8));
    *s = if multiline { s[3..].trim_start_matches('\r').strip_prefix('\n').unwrap_or(&s[3..]) } else { &s[1..] };
    let mut out = String::new();
    loop {
        let c = s.chars().next()?;
        *s = &s[c.len_utf8()..];
        match c {
            c if c == quote => {
                if !multiline {
                    return Some(out);
                }
                let run = s.bytes().take_while(|b| *b == quote as u8).count();
                if run >= 2 {
                    out.extend(std::iter::repeat_n(quote, run - 2));
                    *s = &s[run..];
                    return Some(out);
                }
                out.push(c);
            }
            '\n' | '\r' if !multiline => return None,
            '\\' if quote == '"' => {
                if multiline {
                    let trimmed = s.trim_start_matches([' ', '\t']);
                    if trimmed.starts_with(['\r', '\n']) {
                        *s = trimmed.trim_start();
                        continue;
                    }
                }
                let (escaped, rest) = s.split_at_checked(1)?;
                *s = rest;
                let decoded = match escaped {
                    "\"" => '"',
                    "\\" => '\\',
                    "b" => '\u{8}',
                    "t" => '\t',
                    "n" => '\n',
                    "f" => '\u{c}',
                    "r" => '\r',
                    "u" | "U" => {
                        let (hex, rest) = s.split_at_checked(if escaped == "u" { 4 } else { 8 })?;
                        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                            return None;
                        }
                        *s = rest;
                        char::from_u32(u32::from_str_radix(hex, 16).ok()?)?
                    }
                    _ => return None,
                };
                out.push(decoded);
            }
            _ => out.push(c),
        }
    }
}

/// Only full Windows folder paths can become positional launch arguments from the settings file.
pub fn folder_title(target: &str) -> Option<&str> {
    let b = target.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    if !(drive || (target.starts_with(r"\\") && b.len() > 2)) || target.contains(['\0', '\r', '\n', '"']) {
        return None;
    }
    target.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_handles_spaces_and_rejects_missing_quotes() {
        assert_eq!(command_program(r#" "C:\Program Files\kimpors-files.exe" "%1" "#), Some(r"C:\Program Files\kimpors-files.exe"));
        assert_eq!(command_program("explorer.exe\t%1"), Some("explorer.exe"));
        for bad in ["", "  ", "\"\"", "\"unterminated"] {
            assert_eq!(command_program(bad), None);
        }
    }

    #[test]
    fn absent_snapshots_and_expired_snapshots_are_due() {
        let read = Instant::now();
        assert!(refresh_due(None, read));
        assert!(!refresh_due(Some(read), read + Duration::from_millis(29_999)));
        assert!(refresh_due(Some(read), read + Duration::from_secs(30)));
    }

    #[test]
    fn search_and_folder_targets_keep_windows_paths_and_escape_uri_delimiters() {
        assert_eq!(search_uri("a& ç+#", Some(r"C:\My Files")), "search-ms:query=a%26%20%C3%A7%2B%23&crumb=location:C%3A%5CMy%20Files");
        assert_eq!(search_uri("a/b", None), "search-ms:query=a%2Fb");
        assert_eq!(folder_title(r"\\nas\share\foo, bar\"), Some("foo, bar"));
        assert_eq!(folder_title(r"C:\"), Some("C:"));
        assert_eq!(folder_title("--settings=windows"), None);
    }

    #[test]
    fn pinned_reads_multiline_arrays_and_both_toml_string_kinds() {
        let input = r####"
message = """
pinned = ["fake"]
"""
other = [ "a", { pinned = "also fake" } ]
pinned = [ "C:\\My Projects\\\u00e9", # a comment with a closing ]
    '\\nas\share\folder, #1',
]
[other]
pinned = ['D:\Another']
"####;
        assert_eq!(pinned_folders(input), Some(vec![r"C:\My Projects\é".into(), r"\\nas\share\folder, #1".into()]));
    }

    #[test]
    fn missing_or_malformed_pins_fall_back() {
        for input in ["", "[other]\npinned = ['C:\\Stuff']", "pinned = ['C:\\Stuff' 'bad']", r#"pinned = ["C:\bad\q"]"#, "pinned = [42]"] {
            assert_eq!(pinned_folders(input), None);
        }
        assert_eq!(pinned_folders("pinned = [] # empty\r\n"), Some(vec![]));
    }
}
