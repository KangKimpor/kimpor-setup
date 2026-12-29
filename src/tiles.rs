//! Finished icon tiles on disk, and the helper process that makes them.
//!
//! Asking the shell for icons and names pulls dozens of system libraries into a process, and they
//! never leave. So a short-lived copy of ourselves does it (`--tiles`), writes the results here and
//! exits. The dock only ever reads small files.

use crate::apps::{self, AppInfo, Identity};
use crate::icons::{self, SIZE};
use crate::sys::{Poster, Reply};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::HWND;

/// Our own launcher button, as a tile "path".
pub const LAUNCHER: &str = "launcher";
/// The Recycle Bin has two looks.
pub const TRASH_FULL: &str = "trash-full";
pub const TRASH_EMPTY: &str = "trash-empty";

const MAGIC: &str = "KDTILE1";
const PIXELS: usize = SIZE * SIZE * 4;
/// Apps change their looks with updates that we cannot see, so look again now and then.
const STALE: Duration = Duration::from_secs(14 * 24 * 3600);

/// What an earlier look at something found.
pub struct Seen {
    /// `None` if the shell knows no such thing.
    pub info: Option<AppInfo>,
    pub icon: bool,
    /// Worth looking again.
    pub stale: bool,
}

/// Where everything that can be made again is kept.
pub fn home() -> PathBuf {
    let base = std::env::var_os("KIMPOR_CONFIG_DIR").map(PathBuf::from);
    base.or_else(|| std::env::var_os("LOCALAPPDATA").map(|a| PathBuf::from(a).join("KimporsDock"))).unwrap_or_default()
}

fn dir() -> PathBuf {
    home().join("tiles")
}

fn file(path: &str, clear: bool) -> PathBuf {
    // FNV-1a: stable between versions of the compiler, unlike the standard hasher.
    let hash = path.bytes().map(|b| b.to_ascii_lowercase()).chain([clear as u8]).fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
    dir().join(format!("{hash:016x}.tile"))
}

/// When the thing itself last changed; zero for shell items, which have no date.
fn stamp(path: &str) -> u64 {
    let time = fs::metadata(path).and_then(|m| m.modified()).ok();
    time.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64)
}

/// The header takes one line each for magic, path, stamp, name, app id and executable. Pixels come
/// last, or not at all if there is no icon.
fn split(data: &[u8]) -> Option<([&str; 6], &[u8])> {
    let mut rest = data;
    let mut head = [""; 6];
    for h in &mut head {
        let n = rest.iter().position(|b| *b == b'\n')?;
        *h = std::str::from_utf8(&rest[..n]).ok()?;
        rest = &rest[n + 1..];
    }
    (head[0] == MAGIC && (rest.is_empty() || rest.len() == PIXELS)).then_some((head, rest))
}

fn read(path: &str, clear: bool) -> Option<(Vec<u8>, usize)> {
    let data = fs::read(file(path, clear)).ok()?;
    let (head, px) = split(&data)?;
    let (ours, n) = (head[1].eq_ignore_ascii_case(path), px.len());
    ours.then_some((data, n))
}

pub fn pixels(path: &str, clear: bool) -> Option<Vec<u8>> {
    let (mut data, n) = read(path, clear)?;
    data.drain(..data.len() - n);
    (n > 0).then_some(data)
}

pub fn find(path: &str, clear: bool) -> Option<Seen> {
    use std::io::Read;
    let to = file(path, clear);
    let mut f = fs::File::open(&to).ok()?;
    let meta = f.metadata().ok()?;
    let file_len = meta.len() as usize;
    // Read only the header instead of the full 64 KB pixel payload.
    let mut buf = [0u8; 4096];
    let mut filled = 0usize;
    while filled < buf.len() && filled < file_len {
        let n = f.read(&mut buf[filled..]).ok()?;
        if n == 0 {
            break;
        }
        filled += n;
        if buf[..filled].iter().filter(|b| **b == b'\n').count() >= 6 {
            break;
        }
    }
    let header_bytes = &buf[..filled];
    let mut rest = header_bytes;
    let mut head = [""; 6];
    for h in &mut head {
        let n = rest.iter().position(|b| *b == b'\n')?;
        *h = std::str::from_utf8(&rest[..n]).ok()?;
        rest = &rest[n + 1..];
    }
    let header_len = header_bytes.len() - rest.len();
    let px_len = file_len.checked_sub(header_len)?;
    if head[0] != MAGIC || !head[1].eq_ignore_ascii_case(path) || (px_len != 0 && px_len != PIXELS) {
        return None;
    }
    let age = meta.modified().ok().and_then(|t| SystemTime::now().duration_since(t).ok());
    let stale = head[2].parse() != Ok(stamp(path)) || age.is_some_and(|a| a > STALE);
    let info = (!head[3].is_empty()).then(|| AppInfo { id: Identity { aumid: head[4].into(), exe: head[5].into() }, name: head[3].into(), path: path.into() });
    Some(Seen { info, icon: px_len > 0, stale })
}

fn store(path: &str, clear: bool, info: Option<&AppInfo>, px: &[u8]) {
    let line = |s: &str| s.replace(['\n', '\r'], " ");
    let (name, aumid, exe) = info.map_or(Default::default(), |i| (line(&i.name), line(&i.id.aumid), line(&i.id.exe)));
    let mut data = format!("{MAGIC}\n{path}\n{}\n{name}\n{aumid}\n{exe}\n", stamp(path)).into_bytes();
    data.extend_from_slice(px);
    let to = file(path, clear);
    let _ = fs::create_dir_all(dir());
    // Another copy may be reading: swap the finished file in.
    static N: AtomicU32 = AtomicU32::new(0);
    let tmp = to.with_extension(format!("{}-{}", std::process::id(), N.fetch_add(1, Relaxed)));
    if fs::write(&tmp, data).is_ok() && fs::rename(&tmp, &to).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

/// How long the shell may take over one icon, give or take as much again.
const PATIENCE: Duration = Duration::from_secs(10);

/// Makes tiles off the UI thread and reports each as it is ready. The windows, if any, are asked
/// for their icon when the shell has none.
pub fn fetch(out: Poster, clear: bool, want: Vec<(String, Option<isize>)>) {
    let _ = std::thread::Builder::new().name("tiles".into()).stack_size(256 << 10).spawn(move || {
        for want in want.chunk_by(fits()) {
            let mut left: Vec<_> = want.iter().collect();
            let done = |line: &str, left: &mut Vec<&(String, Option<isize>)>| {
                let Some(i) = left.iter().position(|w| w.0 == line) else { return };
                let (path, window) = left.remove(i);
                let seen = find(path, clear);
                let known = seen.as_ref().is_some_and(|s| s.info.is_some()) || !path.starts_with("shell:");
                if known && seen.as_ref().is_none_or(|s| !s.icon) {
                    if let Some(px) = window.and_then(|w| icons::from_window(HWND(w as *mut _), clear)) {
                        let info = seen.and_then(|s| s.info).unwrap_or_else(|| apps::unnamed(path));
                        store(path, clear, Some(&info), &px);
                    }
                }
                out.send(Reply::Tile(path.clone(), clear));
            };
            while !left.is_empty() {
                let Some(from) = helper(clear, left.iter().map(|w| w.0.as_str())) else {
                    want.iter().for_each(|w| done(&w.0, &mut left));
                    break;
                };
                BufReader::new(from).lines().map_while(Result::ok).for_each(|l| done(&l, &mut left));
                // Some shell extension crashed or stalled it: go on without the one it was at.
                if let Some(w) = left.first() {
                    done(&w.0, &mut left);
                }
            }
        }
    });
}

/// Splits paths into groups that fit on a command line, which holds 32k characters.
fn fits<T>() -> impl FnMut(&(String, T), &(String, T)) -> bool {
    let mut used = 0;
    move |a, b| {
        used = used.max(a.0.len() + 3) + b.0.len() + 3;
        let ok = used <= 24_000;
        used *= ok as usize;
        ok
    }
}

fn helper<'a>(clear: bool, paths: impl Iterator<Item = &'a str>) -> Option<std::process::ChildStdout> {
    const BELOW_NORMAL: u32 = 0x4000;
    let mut c = Command::new(std::env::current_exe().ok()?);
    c.arg("--tiles").arg(if clear { "1" } else { "0" }).args(paths);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(BELOW_NORMAL).spawn().ok()?.stdout
}

/// The helper process: `--tiles <clear> <path>...`. Prints each path once its tile is written.
pub fn make(mut args: impl Iterator<Item = String>) {
    use windows::Win32::System::{Com::*, Threading::*};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    }
    let clear = args.next().as_deref() == Some("1");
    static MADE: AtomicU32 = AtomicU32::new(0);
    std::thread::spawn(|| {
        let mut seen = u32::MAX;
        while seen != MADE.load(Relaxed) {
            seen = MADE.load(Relaxed);
            std::thread::sleep(PATIENCE);
        }
        // Not a normal exit, which would wait for whatever is stuck.
        unsafe { TerminateProcess(GetCurrentProcess(), 1) }
    });
    for path in args {
        match path.as_str() {
            LAUNCHER => store(LAUNCHER, clear, None, &icons::launcher(clear)),
            TRASH_FULL | TRASH_EMPTY => {
                // Filed under what the bin is now, which may no longer be what was asked for.
                let now = if apps::trash_full() { TRASH_FULL } else { TRASH_EMPTY };
                let px = icons::load("shell:RecycleBinFolder", false, clear).or_else(|| pixels(now, clear));
                store(now, clear, None, &px.unwrap_or_default());
            }
            p => {
                let info = apps::resolve(p);
                // An icon found earlier, perhaps on a window, beats none at all.
                let px = icons::load(p, true, clear).or_else(|| info.as_ref().and_then(|_| pixels(p, clear)));
                store(p, clear, info.as_ref(), &px.unwrap_or_default());
            }
        }
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{path}").and_then(|_| out.flush());
        MADE.fetch_add(1, Relaxed);
    }
    tidy();
}

/// Removes tiles nobody has asked for in a long time, and files a crash left unfinished.
fn tidy() {
    for e in fs::read_dir(dir()).into_iter().flatten().flatten() {
        let limit = if Path::new(&e.file_name()).extension().is_some_and(|x| x == "tile") { STALE * 6 } else { Duration::from_secs(3600) };
        if e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a > limit)) {
            let _ = fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_and_pixels_round_trip() {
        let px = vec![7u8; PIXELS];
        let mut data = format!("{MAGIC}\nC:\\a.lnk\n12\nName\nid\nc:\\a.exe\n").into_bytes();
        data.extend(&px);
        let (head, got) = split(&data).unwrap();
        assert_eq!((head[1], head[3], head[5], got), ("C:\\a.lnk", "Name", "c:\\a.exe", &px[..]));
    }

    #[test]
    fn no_group_is_too_long_for_a_command_line() {
        for size in [10, 9_000, 13_000, 20_000] {
            let want: Vec<_> = (0..40).map(|i| ("x".repeat(size + i % 7), ())).collect();
            let groups: Vec<_> = want.chunk_by(fits()).collect();
            assert!(groups.iter().all(|g| g.len() == 1 || g.iter().map(|w| w.0.len() + 3).sum::<usize>() <= 24_000));
            assert_eq!(groups.len(), [1, 20, 40, 40][[10, 9_000, 13_000, 20_000].iter().position(|s| *s == size).unwrap()]);
        }
    }

    #[test]
    fn damaged_tiles_are_refused() {
        assert!(split(b"").is_none());
        assert!(split(b"KDTILE1\na\n0\n").is_none(), "cut off in the header");
        assert!(split(b"KDTILE1\na\n0\n\n\n\nshort").is_none(), "cut off in the pixels");
        assert!(split(b"OTHER\na\n0\n\n\n\n").is_none());
        assert!(split(b"KDTILE1\na\n0\n\n\n\n").is_some_and(|t| t.1.is_empty()), "no icon is a valid answer");
    }
}
