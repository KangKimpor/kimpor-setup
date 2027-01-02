//! Updates for the one-file program: finds a new version, keeps it ready and puts it in this program's place.
//!
//! WHY NOT VELOPACK (`installer.rs`): it only updates copies its own installer made, and Kimpor's Files is a single exe the user keeps
//! where they like. `installer.rs` still holds the state every part of the interface reads; this module does the work for it.
//!
//! THE SWAP. Windows does not let a running program be overwritten, but it can be renamed: the program becomes `<name>.old.exe`, the
//! new one takes its name. The old one then runs once more as a helper ([`FINISH_ARG`]) that waits for this process to end, starts the
//! new one and watches it. A new one that cannot be started, or ends with an error before it says that it runs ([`started`]), is
//! taken away again and the old one is back. docs/superpowers/specs/2026-12-31-updates-design.md

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};

use crate::installer::{State, newer_than_waiting, set, version};

/// The releases of the program's own public repository.
pub(crate) const DOWNLOADS: &str = "https://github.com/KangKimpor/kimpor-setup/releases";
const PROGRAM: &str = "kimporfiles.exe";
const FEED: &str = "latest.json";
const WAITING: &str = "waiting.json";
const STARTED: &str = "started";
const FAILED: &str = "failed.txt";
const SHELL_PENDING: &str = "shell-pending.txt";
/// `--finish-update <pid> <program> <version> <arguments of the start>...`
const FINISH_ARG: &str = "--finish-update";
const UPDATED_ENV: &str = "KIMPORS_FILES_UPDATED";
/// How long the helper watches the new program. One that still runs then is a slow start, not a failed one.
const WATCH: Duration = Duration::from_secs(90);
/// How long the new program has to run before it says that it does.
const SETTLED: Duration = Duration::from_secs(5);
const MAX_SIZE: u64 = 1 << 30;

/// The start being an update's first one: read from the environment once, before anything can inherit it.
static UPDATED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// What a check found and did not download.
static AVAILABLE: std::sync::Mutex<Option<Release>> = std::sync::Mutex::new(None);
/// Serializes checks, downloads and changes to the waiting update within this process.
static WORKING: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Release {
    version: String,
    sha256: String,
    size: u64,
}

/// The feed, checked: the version becomes part of an address and of file names, so it is numbers and dots only.
fn parse_feed(text: &str) -> Result<Release, String> {
    let r: Release = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("the update list cannot be read: {e}"))?;
    let parts: Vec<&str> = r.version.split('.').collect();
    if parts.len() != 3 || parts.iter().any(|p| p.is_empty() || p.len() > 6 || !p.bytes().all(|b| b.is_ascii_digit())) {
        return Err("the update list names no version".into());
    }
    if r.sha256.len() != 64 || !r.sha256.bytes().all(|b| b.is_ascii_hexdigit()) || r.size == 0 || r.size > MAX_SIZE {
        return Err("the update list is damaged".into());
    }
    Ok(Release { sha256: r.sha256.to_ascii_lowercase(), ..r })
}

/// A base address for a test copy. Never read in the user's own copy: it decides which program is started.
fn test_feed() -> Option<String> {
    if !crate::is_test_profile() {
        return None;
    }
    std::env::var("KIMPORS_UPDATE_FEED").ok().filter(|v| !v.is_empty())
}

fn feed_url(test: Option<&str>) -> String {
    match test {
        Some(base) => format!("{base}/{FEED}"),
        None => format!("{DOWNLOADS}/latest/download/{FEED}"),
    }
}

fn program_url(test: Option<&str>, version: &str) -> String {
    match test {
        Some(base) => format!("{base}/{PROGRAM}"),
        None => format!("{DOWNLOADS}/download/v{version}/{PROGRAM}"),
    }
}

/// Whether this copy updates itself: the bundled program (a development build is not one), and not a test copy unless it asks for it.
pub fn usable() -> bool {
    cfg!(kimpor_dock_embedded) && !rf_win::package::is_packaged() && (!crate::is_test_profile() || test_feed().is_some())
}

/// Seconds until the first look after a start.
pub fn first_look() -> u64 {
    if test_feed().is_some() { 2 } else { 30 }
}

fn dir() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join("Update"))
}

/// The update that waits in `dir`: newer than `current`, its file there in full, and not one that was undone.
fn waiting_in(dir: &Path, current: &str) -> Option<Release> {
    let r = parse_feed(&std::fs::read_to_string(dir.join(WAITING)).ok()?).ok()?;
    let whole = std::fs::metadata(dir.join(PROGRAM)).is_ok_and(|m| m.is_file() && m.len() == r.size);
    (whole && newer_than_waiting(&r.version, current) && !failed_in(dir, &r.version)).then_some(r)
}

fn failed_in(dir: &Path, version: &str) -> bool {
    std::fs::read_to_string(dir.join(FAILED)).is_ok_and(|v| v.trim() == version)
}

fn forget_waiting(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(WAITING));
    let _ = std::fs::remove_file(dir.join(PROGRAM));
}

/// Looks for an update; with `download` it is fetched too. `quiet`: the look nobody asked for. Blocking.
pub fn check(download: bool, quiet: bool) {
    let _one = WORKING.lock().unwrap_or_else(|p| p.into_inner());
    let Some(dir) = dir() else { return set(State::NotInstalled) };
    let waiting = waiting_in(&dir, &version());
    if !(quiet && waiting.is_some()) {
        set(State::Checking);
    }
    let found = read_feed(&dir);
    let ready = |r: &Release| set(State::Ready(r.version.clone()));
    match (found, waiting) {
        (Ok(new), Some(old)) if !newer_than_waiting(&new.version, &old.version) => ready(&old),
        (Err(e), Some(old)) => {
            log::info!("update: the look failed ({e}); {} still waits", old.version);
            ready(&old);
        }
        (Err(e), None) => set(State::Failed(e)),
        (Ok(new), _) if !newer_than_waiting(&new.version, &version()) => set(State::UpToDate),
        // undone once: only a look the user asked for offers it again
        (Ok(new), _) if quiet && failed_in(&dir, &new.version) => set(State::UpToDate),
        (Ok(new), _) if download => fetch(&dir, &new),
        (Ok(new), _) => {
            let v = new.version.clone();
            *AVAILABLE.lock().unwrap_or_else(|p| p.into_inner()) = Some(new);
            set(State::Available(v));
        }
    }
}

/// The Download button. Blocking.
pub fn download_available() {
    let kept = AVAILABLE.lock().unwrap_or_else(|p| p.into_inner()).take();
    match (kept, dir()) {
        (Some(r), Some(dir)) => {
            let _one = WORKING.lock().unwrap_or_else(|p| p.into_inner());
            fetch(&dir, &r)
        }
        _ => check(true, false),
    }
}

fn read_feed(dir: &Path) -> Result<Release, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let file = dir.join(format!("{FEED}.{}.tmp", std::process::id()));
    let got = crate::addons::download(&feed_url(test_feed().as_deref()), &file, 0, &|_| {}, &|| false);
    let text = got.and_then(|_| std::fs::read_to_string(&file).map_err(|e| e.to_string()));
    let _ = std::fs::remove_file(&file);
    parse_feed(&text?)
}

fn fetch(dir: &Path, r: &Release) {
    set(State::Downloading(r.version.clone(), 0));
    let part = dir.join(format!("{PROGRAM}.{}.tmp", std::process::id()));
    let progress = |done: u64| set(State::Downloading(r.version.clone(), (done * 100 / r.size).min(100) as u8));
    let kept = crate::addons::download(&program_url(test_feed().as_deref(), &r.version), &part, r.size, &progress, &|| false).and_then(|hash| keep(dir, &part, r, &hash));
    let _ = std::fs::remove_file(&part);
    match kept {
        Ok(()) => {
            log::info!("update: {} is downloaded and waits", r.version);
            set(State::Ready(r.version.clone()));
        }
        Err(e) => {
            log::warn!("update: {} was not taken: {e}", r.version);
            set(State::Failed(e));
        }
    }
}

/// Makes the downloaded `part` the update that waits, if it is the file the feed named. The list is written last: without it nothing waits.
fn keep(dir: &Path, part: &Path, r: &Release, hash: &str) -> Result<(), String> {
    let size = std::fs::metadata(part).map_err(|e| e.to_string())?.len();
    if size != r.size || !hash.eq_ignore_ascii_case(&r.sha256) {
        return Err("the download is damaged".into());
    }
    forget_waiting(dir);
    let _ = std::fs::remove_file(dir.join(FAILED));
    std::fs::rename(part, dir.join(PROGRAM)).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(WAITING), serde_json::to_vec(r).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

fn sha256_of(path: &Path) -> Result<String, String> {
    let mut hash = Sha256::new();
    std::fs::File::open(path).and_then(|mut f| std::io::copy(&mut f, &mut hash)).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// `C:\Tools\kimporfiles.exe` and "old": `C:\Tools\kimporfiles.old.exe`.
fn beside(exe: &Path, word: &str) -> PathBuf {
    let stem = exe.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    exe.with_file_name(format!("{stem}.{word}.exe"))
}

/// Puts a copy of `staged` in the place of `exe`, which is kept as `<name>.old.exe` (returned). The copy is what is checked, so what
/// was checked is what will run. On any failure `exe` is as it was.
fn swap(exe: &Path, staged: &Path, sha256: &str) -> Result<PathBuf, String> {
    let (new, old) = (beside(exe, "new"), beside(exe, "old"));
    let fail = |e: String| {
        let _ = std::fs::remove_file(&new);
        Err(e)
    };
    if let Err(e) = std::fs::copy(staged, &new) {
        return fail(format!("{}: {e}", new.display()));
    }
    match sha256_of(&new) {
        Ok(h) if h == sha256 => {}
        Ok(_) => return fail("the downloaded update is damaged".into()),
        Err(e) => return fail(e),
    }
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(exe, &old) {
        return fail(format!("{}: {e}", exe.display()));
    }
    if let Err(e) = std::fs::rename(&new, exe) {
        let _ = std::fs::rename(&old, exe);
        return fail(format!("{}: {e}", exe.display()));
    }
    Ok(old)
}

/// The old program back in its place after [`swap`].
fn undo(exe: &Path, old: &Path) -> std::io::Result<()> {
    let bad = beside(exe, "bad");
    let _ = std::fs::remove_file(&bad);
    if exe.exists() {
        std::fs::rename(exe, &bad)?;
    }
    if let Err(e) = std::fs::rename(old, exe) {
        // (a program that does not start is better than none at this address: shortcuts and the default file manager point here)
        let _ = std::fs::rename(&bad, exe);
        return Err(e);
    }
    let _ = std::fs::remove_file(&bad);
    Ok(())
}

fn undo_after_error(exe: &Path, old: &Path, error: String) -> String {
    match undo(exe, old) {
        Ok(()) => error,
        Err(e) => format!("{error}; could not restore the old program: {e}"),
    }
}

/// Keeps the backup until the guard sees the updated shell host become ready.
fn swap_for_shell(exe: &Path, dir: &Path, r: &Release) -> Result<PathBuf, String> {
    let old = swap(exe, &dir.join(PROGRAM), &r.sha256)?;
    let pending = dir.join(SHELL_PENDING);
    if let Err(e) = std::fs::write(&pending, &r.version) {
        let _ = std::fs::remove_file(&pending);
        return Err(undo_after_error(exe, &old, format!("{}: {e}", pending.display())));
    }
    Ok(old)
}

fn swap_for_running_shell(exe: &Path, dir: &Path, r: &Release, restart: impl FnOnce() -> bool) -> Result<PathBuf, String> {
    let old = swap_for_shell(exe, dir, r)?;
    if !restart() {
        let _ = std::fs::remove_file(dir.join(SHELL_PENDING));
        return Err(undo_after_error(exe, &old, "the running shell could not be restarted".into()));
    }
    Ok(old)
}

/// Replaces this program by the update that waits and starts the helper. The caller ends this process at once after `Ok`.
fn apply(args: &[String], stop_dock: bool) -> Result<(), String> {
    let _one = WORKING.lock().unwrap_or_else(|p| p.into_inner());
    let dir = dir().ok_or("no settings folder")?;
    if dir.join(SHELL_PENDING).exists() {
        return Err("the shell is still starting after an update".into());
    }
    let r = waiting_in(&dir, &version()).ok_or("no update waits")?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let shell = crate::dock::control::shell_session_owns_the_dock();
    let old = if shell {
        swap_for_running_shell(&exe, &dir, &r, restart_the_shell)?
    } else {
        swap(&exe, &dir.join(PROGRAM), &r.sha256)?
    };
    // before the new one starts: a release that says a wrong version of itself would be applied again at every start
    forget_waiting(&dir);
    let _ = std::fs::remove_file(dir.join(STARTED));
    if !shell && stop_dock {
        stop_the_dock();
    }
    let helper = Command::new(&old).arg(FINISH_ARG).arg(std::process::id().to_string()).arg(&exe).arg(&r.version).args(args).current_dir(std::env::temp_dir()).spawn();
    if let Err(e) = helper {
        if shell {
            let _ = std::fs::remove_file(dir.join(SHELL_PENDING));
        }
        return Err(undo_after_error(&exe, &old, e.to_string()));
    }
    Ok(())
}

/// Without Explorer the running shell host is the old program too; its guard starts the one that is there now.
fn restart_the_shell() -> bool {
    rf_win::single_instance::send_to(crate::dock::control::APP, "restart")
}

fn stop_the_dock() {
    #[cfg(kimpor_dock_embedded)]
    if let Err(e) = crate::kimpor_dock::stop_for_update() {
        log::warn!("update: the Dock did not quit: {e:#}");
    }
}

/// "Restart and update". Comes back only when there was no restart.
pub fn restart(stop_dock: bool) -> Result<(), String> {
    apply(&[], stop_dock)?;
    // a launch in the next moments must not be forwarded to a process that ends now (see rf_win::handover)
    rf_win::handover::GATE.leave_now();
    crate::end_after_pdf(0);
    std::process::exit(0)
}

/// Whether a start with this first argument may apply the waiting update: one the user means as "open Files", and the start at
/// sign-in, when nothing is open yet. Not for the version put off with "Later".
fn applies_at_start(first: Option<&str>, waiting: &str, dismissed: Option<&str>) -> bool {
    let sign_in = first == Some(crate::background::START_ARG) && dismissed != Some(waiting);
    sign_in || crate::installer::applies_update_at_start(first, false, Some(waiting), dismissed)
}

/// Whether this process is the shell host its guard just started. Nothing of this session runs yet then, so it may put a waiting update in
/// place itself, and the guard starts the new one. Everything else in such a session leaves the update to it.
fn as_shell_host() -> bool {
    std::env::var_os(rf_win::shellhost::ready::VAR).is_some()
}

/// The first thing of a start: the helper's work, or an update that waits. Ends the process when it did either.
pub fn at_start() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(FINISH_ARG) {
        finish(&args[1..]);
        std::process::exit(0);
    }
    if std::env::var_os(UPDATED_ENV).is_some() {
        // SAFETY: nothing else runs yet at this point of the start
        unsafe { std::env::remove_var(UPDATED_ENV) };
        UPDATED.store(true, std::sync::atomic::Ordering::Relaxed);
        return;
    }
    if !usable() || (std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_some() && test_feed().is_none()) {
        return;
    }
    if as_shell_host() {
        let _one = WORKING.lock().unwrap_or_else(|p| p.into_inner());
        if let (Some(dir), Ok(exe)) = (dir(), std::env::current_exe())
            && !dir.join(SHELL_PENDING).exists()
            && let Some(r) = waiting_in(&dir, &version())
            && crate::settings::Settings::dismissed_update_only().as_deref() != Some(r.version.as_str())
        {
            let swapped = swap_for_shell(&exe, &dir, &r);
            // applied or not, it is not tried again at every start
            forget_waiting(&dir);
            match swapped {
                Ok(_) => std::process::exit(crate::EXIT_RESTART),
                Err(e) => log::warn!("update: could not apply {} at shell start: {e}", r.version),
            }
        }
        return;
    }
    let Some(r) = dir().and_then(|d| waiting_in(&d, &version())) else { return };
    let dismissed = crate::settings::Settings::dismissed_update_only();
    if crate::dock::control::shell_session_owns_the_dock() {
        return;
    }
    if !applies_at_start(args.first().map(String::as_str), &r.version, dismissed.as_deref()) || rf_win::single_instance::is_running(&rf_win::single_instance::instance_name()) {
        return;
    }
    let dock = crate::settings::Settings::load_readonly().is_some_and(|s| s.kimpor_dock_enabled);
    if apply(&args, dock).is_ok() {
        std::process::exit(0);
    }
}

/// What the watch of the new program says: `Some(true)` it runs, `Some(false)` it failed, `None` look again. A start that ends
/// without an error handed itself to a running Files.
fn verdict(started: bool, ended: Option<i32>, waited: Duration) -> Option<bool> {
    match ended {
        _ if started => Some(true),
        Some(code) => Some(code == 0),
        None if waited >= WATCH => Some(true),
        None => None,
    }
}

/// The helper: this is the old program, under its `.old.exe` name.
fn finish(args: &[String]) {
    let [pid, exe, version, rest @ ..] = args else { return };
    let (Ok(pid), exe, Some(dir)) = (pid.parse::<u32>(), PathBuf::from(exe), dir()) else { return };
    let Ok(me) = std::env::current_exe() else { return };
    // only the program this one was renamed from
    if me != beside(&exe, "old") {
        return;
    }
    rf_win::single_instance::wait_for_process(pid);
    let start = |updated: bool| {
        let mut c = Command::new(&exe);
        c.args(rest).current_dir(std::env::temp_dir());
        if updated {
            c.env(UPDATED_ENV, "1");
        }
        c.spawn()
    };
    let runs = start(true).is_ok_and(|mut child| {
        let began = Instant::now();
        loop {
            let ended = child.try_wait().ok().flatten().map(|s| s.code().unwrap_or(-1));
            if let Some(v) = verdict(dir.join(STARTED).exists(), ended, began.elapsed()) {
                return v;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    if runs {
        return;
    }
    let _ = std::fs::write(dir.join(FAILED), version);
    // (Windows holds the file of a program that just ended for a moment)
    for _ in 0..20 {
        if undo(&exe, &me).is_ok() {
            let _ = std::fs::remove_file(dir.join(SHELL_PENDING));
            if crate::dock::control::shell_session_owns_the_dock() && !restart_the_shell() {
                log::warn!("update: the shell host could not be told to restart");
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let _ = start(false);
}

fn tidy_executables(dir: &Path, exe: &Path) {
    let _ = std::fs::remove_file(beside(exe, "new"));
    if !dir.join(SHELL_PENDING).exists() {
        for word in ["old", "bad"] {
            let _ = std::fs::remove_file(beside(exe, word));
        }
    }
}

/// Called once the program is up: tells the helper so after a moment, and removes what an update left behind.
pub fn started() {
    if !usable() {
        return;
    }
    let first = UPDATED.load(std::sync::atomic::Ordering::Relaxed);
    let _ = std::thread::Builder::new().name("update-tidy".into()).spawn(move || {
        let (Some(dir), Ok(exe)) = (dir(), std::env::current_exe()) else { return };
        if first {
            std::thread::sleep(SETTLED);
            let _ = std::fs::write(dir.join(STARTED), version());
            log::info!("update: this is the first start of {}", version());
        }
        // (the helper is the old file: it ends right after it saw the sign)
        std::thread::sleep(Duration::from_secs(3));
        let Ok(_one) = WORKING.try_lock() else { return };
        tidy_executables(&dir, &exe);
        let _ = std::fs::remove_file(dir.join(STARTED));
        if waiting_in(&dir, &version()).is_none() {
            forget_waiting(&dir);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kf-update-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn release(version: &str, bytes: &[u8]) -> Release {
        Release { version: version.into(), sha256: Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect(), size: bytes.len() as u64 }
    }

    fn stage(dir: &Path, r: &Release, bytes: &[u8]) -> Result<(), String> {
        let part = dir.join("part");
        std::fs::write(&part, bytes).unwrap();
        let hash = sha256_of(&part).unwrap();
        keep(dir, &part, r, &hash)
    }

    #[test]
    fn the_feed_is_read_and_a_wrong_one_is_refused() {
        let hash = "AB".repeat(32);
        let feed = |v: &str, h: &str, s: &str| format!(r#"{{"version":"{v}","sha256":"{h}","size":{s},"more":1}}"#);
        assert_eq!(parse_feed(&feed("0.4.0", &hash, "12")).unwrap(), Release { version: "0.4.0".into(), sha256: hash.to_lowercase(), size: 12 });
        // (PowerShell writes a mark at the start of a file)
        assert!(parse_feed(&format!("\u{feff}{}", feed("0.4.0", &hash, "12"))).is_ok());
        for bad in ["../../x", "0.4", "0.4.0-beta", "v0.4.0", "0..1", ""] {
            assert!(parse_feed(&feed(bad, &hash, "12")).is_err(), "{bad}");
        }
        assert!(parse_feed(&feed("0.4.0", "abc", "12")).is_err());
        assert!(parse_feed(&feed("0.4.0", &hash, "0")).is_err());
        assert!(parse_feed(&feed("0.4.0", &hash, "99999999999")).is_err());
        assert!(parse_feed("<html>Not Found</html>").is_err());
    }

    #[test]
    fn the_program_only_comes_from_its_own_repository() {
        assert_eq!(feed_url(None), "https://github.com/KangKimpor/kimpor-setup/releases/latest/download/latest.json");
        assert_eq!(program_url(None, "0.4.0"), "https://github.com/KangKimpor/kimpor-setup/releases/download/v0.4.0/kimporfiles.exe");
    }

    #[test]
    fn only_a_whole_and_newer_update_waits() {
        let d = temp("waits");
        let r = release("0.4.0", b"new program");
        assert!(stage(&d, &r, b"new progra").is_err(), "a cut download");
        assert!(stage(&d, &r, b"bad program").is_err(), "a damaged one");
        assert_eq!(waiting_in(&d, "0.3.0"), None);
        stage(&d, &r, b"new program").unwrap();
        assert_eq!(waiting_in(&d, "0.3.0"), Some(r.clone()));
        assert_eq!(waiting_in(&d, "0.4.0"), None, "it is this version");
        assert_eq!(waiting_in(&d, "0.10.0"), None);
        std::fs::write(d.join(FAILED), "0.4.0\r\n").unwrap();
        assert_eq!(waiting_in(&d, "0.3.0"), None, "it was undone");
        std::fs::remove_file(d.join(FAILED)).unwrap();
        std::fs::write(d.join(PROGRAM), b"new").unwrap();
        assert_eq!(waiting_in(&d, "0.3.0"), None, "its file is not whole");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn the_swap_keeps_the_old_program_and_can_be_undone() {
        let d = temp("swap");
        let (exe, staged) = (d.join("kimporfiles.exe"), d.join("staged"));
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(&staged, b"new").unwrap();
        // what an update before this one left does not stand in the way
        std::fs::write(d.join("kimporfiles.old.exe"), b"older").unwrap();
        let old = swap(&exe, &staged, &release("1.0.0", b"new").sha256).unwrap();
        assert_eq!(old, d.join("kimporfiles.old.exe"));
        assert_eq!((std::fs::read(&exe).unwrap(), std::fs::read(&old).unwrap()), (b"new".to_vec(), b"old".to_vec()));
        undo(&exe, &old).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert!(!old.exists() && !d.join("kimporfiles.bad.exe").exists() && !d.join("kimporfiles.new.exe").exists());
        // also when the new file was taken away (an antivirus program)
        let old = swap(&exe, &staged, &release("1.0.0", b"new").sha256).unwrap();
        std::fs::remove_file(&exe).unwrap();
        undo(&exe, &old).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_swap_that_fails_leaves_the_program_alone() {
        let d = temp("noswap");
        let (exe, staged) = (d.join("kimporfiles.exe"), d.join("staged"));
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(&staged, b"changed on the disk").unwrap();
        assert!(swap(&exe, &staged, &release("1.0.0", b"new").sha256).is_err());
        assert!(swap(&exe, &d.join("missing"), "").is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert!(!d.join("kimporfiles.new.exe").exists() && !d.join("kimporfiles.old.exe").exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn tidy_keeps_the_backup_until_the_shell_is_ready() {
        let d = temp("shell-tidy");
        let exe = d.join("files.exe");
        let old = beside(&exe, "old");
        let new = beside(&exe, "new");
        std::fs::write(&old, b"backup").unwrap();
        std::fs::write(&new, b"scratch").unwrap();
        std::fs::write(d.join(SHELL_PENDING), "1.0.0").unwrap();

        tidy_executables(&d, &exe);
        assert!(old.is_file());
        assert!(!new.exists());

        std::fs::remove_file(d.join(SHELL_PENDING)).unwrap();
        tidy_executables(&d, &exe);
        assert!(!old.exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_failed_shell_restart_restores_the_program_and_keeps_the_update_staged() {
        let d = temp("shell-restart");
        let exe = d.join("files.exe");
        let r = release("1.0.0", b"new");
        std::fs::write(&exe, b"old").unwrap();
        stage(&d, &r, b"new").unwrap();

        let result = swap_for_running_shell(&exe, &d, &r, || {
            assert_eq!(std::fs::read(&exe).unwrap(), b"new");
            assert_eq!(std::fs::read_to_string(d.join(SHELL_PENDING)).unwrap(), r.version);
            false
        });
        assert_eq!(result.unwrap_err(), "the running shell could not be restarted");
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert_eq!(waiting_in(&d, "0.9.0"), Some(r));
        assert!(!d.join(SHELL_PENDING).exists());
        assert!(!beside(&exe, "old").exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn only_an_error_before_the_sign_undoes_an_update() {
        let s = Duration::from_secs;
        assert_eq!(verdict(false, None, s(1)), None);
        assert_eq!(verdict(true, None, s(6)), Some(true));
        assert_eq!(verdict(false, Some(0xC000_0409u32 as i32), s(1)), Some(false));
        assert_eq!(verdict(false, Some(0), s(1)), Some(true), "handed over to a running Files");
        assert_eq!(verdict(false, None, WATCH), Some(true), "slow, not broken");
        assert_eq!(verdict(true, Some(1), s(20)), Some(true), "it ran");
    }

    #[test]
    fn a_waiting_update_is_applied_by_the_users_start_and_the_sign_in_only() {
        let on = |a: Option<&str>| applies_at_start(a, "0.4.0", None);
        assert!(on(None) && on(Some(r"C:\Users")) && on(Some(crate::background::START_ARG)));
        assert!(!on(Some("--pick")) && !on(Some("--thumb-helper")) && !on(Some("--quick-search")));
        for a in [None, Some(crate::background::START_ARG)] {
            assert!(!applies_at_start(a, "0.4.0", Some("0.4.0")), "Later");
            assert!(applies_at_start(a, "0.5.0", Some("0.4.0")));
        }
    }
}
