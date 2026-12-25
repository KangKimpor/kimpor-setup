//! What is installed, and how often each app gets used.
//!
//! Listing the apps goes through the shell, so like the icons it happens in the helper process
//! (`--apps`), which leaves a small text file here. Opening the launcher only reads that file.

use crate::apps::{self, APPS};
use crate::sys::{Poster, Reply};
use crate::tiles;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::{Interface, HSTRING};
use windows::Win32::Storage::EnhancedStorage::PKEY_Link_TargetParsingPath;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::*;

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub path: String,
    /// The name as it is compared with what gets typed.
    key: String,
    /// How much it has been used, recent times counting more.
    pub weight: f32,
}

fn file(name: &str) -> PathBuf {
    tiles::home().join(name)
}

fn write(name: &str, text: &str) {
    let to = file(name);
    let tmp = to.with_extension(format!("{}", std::process::id()));
    let _ = fs::create_dir_all(tiles::home());
    if fs::write(&tmp, text).is_ok() && fs::rename(&tmp, &to).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Every app in alphabetical order.
pub fn load() -> Vec<Entry> {
    let used = fs::read_to_string(file("used.txt")).unwrap_or_default();
    let list = fs::read_to_string(file("apps.txt")).unwrap_or_default();
    parse(&list, &used, now())
}

fn parse(list: &str, used: &str, now: u64) -> Vec<Entry> {
    let used: Vec<(&str, f32)> = uses(used).map(|(p, n, at)| (p, n as f32 / (1.0 + now.saturating_sub(at) as f32 / (7.0 * 86400.0)))).collect();
    let mut out: Vec<Entry> = list
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(path, name)| Entry { name: name.into(), path: path.into(), key: name.to_lowercase(), weight: used.iter().find(|u| u.0 == path).map_or(0.0, |u| u.1) })
        .collect();
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out
}

fn uses(text: &str) -> impl Iterator<Item = (&str, u32, u64)> {
    text.lines().filter_map(|l| {
        let mut p = l.split('\t');
        Some((p.next()?, p.next()?.parse().ok()?, p.next()?.parse().ok()?))
    })
}

/// Notes that an app was started from the launcher.
pub fn count(path: &str) {
    let text = fs::read_to_string(file("used.txt")).unwrap_or_default();
    let mut all: Vec<(&str, u32, u64)> = uses(&text).collect();
    match all.iter_mut().find(|u| u.0 == path) {
        Some(u) => (u.1, u.2) = (u.1.saturating_add(1), now()),
        None => all.push((path, 1, now())),
    }
    write("used.txt", &all.iter().map(|(p, n, at)| format!("{p}\t{n}\t{at}\n")).collect::<String>());
}

/// How well a name answers what was typed, lower is better. Both in lower case.
fn rank(name: &str, typed: &str) -> Option<u32> {
    let words = || name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
    if name.starts_with(typed) {
        Some(0)
    } else if name.match_indices(typed).any(|(i, _)| name[..i].chars().next_back().is_some_and(|c| !c.is_alphanumeric())) {
        Some(1)
    } else if words().filter_map(|w| w.chars().next()).collect::<String>().starts_with(typed) && typed.chars().count() > 1 {
        Some(2)
    } else if typed.chars().count() > 2 && name.contains(typed) {
        Some(3)
    } else {
        // All letters in order, starting with the right one: "phtshp".
        let mut left = typed.chars().filter(|c| !c.is_whitespace()).peekable();
        let first = left.peek().copied();
        name.chars().for_each(|c| _ = left.next_if_eq(&c));
        (typed.chars().count() > 2 && left.peek().is_none() && name.chars().next() == first).then_some(4)
    }
}

/// The apps that answer to `typed`, best first, as positions in `all`.
pub fn search(all: &[Entry], typed: &str) -> Vec<usize> {
    let typed = typed.trim().to_lowercase();
    let mut hits: Vec<(u32, usize)> = all.iter().enumerate().filter_map(|(i, e)| Some((rank(&e.key, &typed)?, i))).collect();
    hits.sort_by(|a, b| a.0.cmp(&b.0).then(all[b.1].weight.total_cmp(&all[a.1].weight)).then(all[a.1].key.len().cmp(&all[b.1].key.len())).then(a.1.cmp(&b.1)));
    hits.into_iter().map(|h| h.1).collect()
}

/// Lists the apps again in the background and reports when the file is there.
pub fn refresh(out: Poster, clear: bool) {
    const BELOW_NORMAL: u32 = 0x4000;
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Relaxed) {
        return; // the one at it takes a while the first time
    }
    let run = move || {
        let Ok(exe) = std::env::current_exe() else { return };
        let mut c = Command::new(exe);
        c.args(["--apps", if clear { "1" } else { "0" }]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(BELOW_NORMAL);
        if let Some(from) = c.spawn().ok().and_then(|c| c.stdout) {
            // An empty line says that the list is done; the rest are tiles that have been made.
            for line in BufReader::new(from).lines().map_while(Result::ok) {
                out.send(if line.is_empty() { Reply::Apps } else { Reply::Tile(line, clear) });
            }
        }
    };
    let spawned = std::thread::Builder::new().name("apps".into()).stack_size(128 << 10).spawn(move || {
        run();
        BUSY.store(false, Relaxed);
    });
    if spawned.is_err() {
        BUSY.store(false, Relaxed);
    }
}

/// The helper process: `--apps <clear>`. Writes the list, then makes whatever tiles are missing.
pub fn make(clear: bool) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    }
    let Some(list) = list() else { return };
    write("apps.txt", &list.iter().map(|(p, n)| format!("{p}\t{n}\n")).collect::<String>());
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out).and_then(|_| out.flush());
    drop(out);
    let missing: Vec<String> = list.into_iter().map(|l| l.0).filter(|p| tiles::find(p, clear).is_none_or(|s| s.stale)).collect();
    if !missing.is_empty() {
        tiles::make([if clear { "1" } else { "0" }.to_string()].into_iter().chain(missing));
    }
}

fn list() -> Option<Vec<(String, String)>> {
    unsafe {
        let folder: IShellItem = SHCreateItemFromParsingName(&HSTRING::from("shell:AppsFolder"), None).ok()?;
        let all: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems).ok()?;
        let mut out = vec![];
        loop {
            let mut one = [None];
            if all.Next(&mut one, None).is_err() {
                break;
            }
            let [Some(item)] = one else { break };
            let text = |kind| item.GetDisplayName(kind).ok().and_then(|p| apps::take(p));
            let (Some(name), Some(id)) = (text(SIGDN_NORMALDISPLAY), text(SIGDN_PARENTRELATIVEPARSING)) else { continue };
            let target = item.cast::<IShellItem2>().ok().and_then(|i| i.GetString(&PKEY_Link_TargetParsingPath).ok()).and_then(|p| apps::take(p)).unwrap_or_default();
            if wanted(&name, &id, &target) {
                out.push((format!("{APPS}{id}"), name));
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

/// Start menu folders are full of things that are not apps: manuals, web links and uninstallers.
fn wanted(name: &str, id: &str, target: &str) -> bool {
    let (n, t) = (name.to_lowercase(), target.to_lowercase());
    let document = [".url", ".htm", ".html", ".chm", ".txt", ".pdf", ".rtf", ".md", ".hlp"].iter().any(|e| t.ends_with(e) || id.to_lowercase().ends_with(e));
    let plain = |s: &str| !s.is_empty() && !s.contains(|c: char| c.is_control());
    plain(name) && plain(id) && !document && !n.starts_with("uninstall") && !n.ends_with("uninstall") && !t.contains("://") && !id.contains("://")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "p\tAdobe Photoshop 2025\nv\tVisual Studio Code\ns\tSpotify\nn\tNotepad\nnp\tNotepad++\nw\tWord\nbroken line\n";

    fn names(typed: &str, used: &str) -> Vec<String> {
        let all = parse(LIST, used, 1000);
        search(&all, typed).into_iter().map(|i| all[i].name.clone()).collect()
    }

    #[test]
    fn finds_apps_the_way_people_type_them() {
        assert_eq!(names("note", ""), ["Notepad", "Notepad++"]);
        assert_eq!(names("PHOTO", ""), ["Adobe Photoshop 2025"]);
        assert_eq!(names("vsc", ""), ["Visual Studio Code"]);
        assert_eq!(names("sptfy", ""), ["Spotify"]);
        assert_eq!(names("xyz", ""), [""; 0]);
        assert_eq!(names("ot", ""), [""; 0], "two letters in the middle of a word are chance");
        assert_eq!(names("code ", ""), ["Visual Studio Code"]);
    }

    #[test]
    fn what_gets_used_comes_first() {
        assert_eq!(names("note", "np\t3\t900\n"), ["Notepad++", "Notepad"]);
        let all = parse(LIST, "s\t5\t1000\nw\t5\t0\nbad\tx\t1\n", 60 * 86400);
        let w = |p: &str| all.iter().find(|e| e.path == p).unwrap().weight;
        assert!(w("s") > w("w") && w("w") > 0.0 && w("n") == 0.0);
    }

    #[test]
    fn leaves_out_what_is_not_an_app() {
        assert!(wanted("Paint", "Microsoft.Paint!App", ""));
        assert!(!wanted("Uninstall Foo", "x", "c:\\foo\\unins.exe"));
        assert!(!wanted("Foo Manual", "x", "c:\\foo\\manual.PDF"));
        assert!(!wanted("Foo Website", "http://foo.example", ""));
        assert!(!wanted("a\tb", "x", ""));
    }
}
