//! Inside the calling app: hand the request to rustyfiles and wait for the answer without
//! freezing the app (its messages keep being pumped while the user picks).

use std::ffi::c_void;
use std::os::windows::io::AsRawHandle as _;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, HANDLE, HMODULE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_WAIT, PeekNamedPipe,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, CreateEventW, GetCurrentProcessId, GetCurrentThreadId, OpenEventW, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW, SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, DispatchMessageW, EnumWindows, GA_ROOT, GWLP_HWNDPARENT, GW_OWNER, GetAncestor, GetWindow, GetWindowThreadProcessId,
    IsHungAppWindow, IsWindow, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostQuitMessage, QS_ALLINPUT,
    SendMessageCallbackW, SetWindowLongPtrW, TranslateMessage, WM_NULL, WM_QUIT,
};
use windows::core::{HSTRING, PCWSTR};

use crate::proto::{ACK_VERSION, PipeMsg, Request, Response, parse_pipe_msg};

/// How long rustyfiles may take to pick up the request (a cold start is well under a second).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long an ack-capable Files has after pipe connect to report that its picker window is up.
const STARTUP_ACK_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the picker window may go without answering (see [`Pinger`]) before falling back.
const HUNG_WINDOW_TIMEOUT: Duration = Duration::from_secs(15);
/// How often liveness is checked while pumping host messages.
const POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Bound each message-pump batch so a host whose handler always reposts messages still checks the
/// pipe event and deadline promptly instead of starving them forever.
const MAX_MSGS_PER_BATCH: usize = 32;
const MAX_BATCH_TIME: Duration = Duration::from_millis(16);

fn ack_event_name(pid: u32) -> String {
    format!(r"Local\rf-dialog-ack-v1-{pid}")
}

/// Announces that this Files process speaks startup-ack protocol v1 (call once from the main app
/// once `picker.rs` sends [`notify_picker_ready`] when the picker window opens).
/// Holding the named event for the life of the process lets the DLL distinguish a stalled newer
/// Files from an older Files that never sends a `Ready` frame.
pub fn advertise_ack_v1() {
    static ACK_EVENT: OnceLock<usize> = OnceLock::new();
    ACK_EVENT.get_or_init(|| {
        let name = HSTRING::from(ack_event_name(unsafe { GetCurrentProcessId() }));
        unsafe { CreateEventW(None, true, false, &name).map_or(0, |h| h.0 as usize) }
    });
}

fn client_advertises_ack_v1(pid: u32) -> bool {
    let name = HSTRING::from(ack_event_name(pid));
    unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &name).map(|h| { let _ = CloseHandle(h); }).is_ok() }
}

/// Whether the DLL's end of the pick pipe is still open. Returns `false` once the DLL fell back
/// to Windows' own dialog and closed the pipe, so a waking picker closes itself without answering.
pub fn pipe_is_open(file: &std::fs::File) -> bool {
    let handle = HANDLE(file.as_raw_handle());
    unsafe { PeekNamedPipe(handle, None, 0, None, None, None).is_ok() }
}

/// Whether the app gave up waiting and shows Windows' own dialog: its DLL disconnected the pipe itself (`PipeDisconnect`), which
/// reads differently from a pipe whose app has ended. The picker must then go away without a word: giving the app's window the
/// foreground or enabling it, right for an app that has ended, would let the user click behind the dialog that is open there.
pub fn host_withdrew(file: &std::fs::File) -> bool {
    let handle = HANDLE(file.as_raw_handle());
    unsafe { PeekNamedPipe(handle, None, 0, None, None, None) }.is_err_and(|e| e.code() == ERROR_PIPE_NOT_CONNECTED.to_hresult())
}

/// Whether a failed answer write means the asking app ended (and its window should be re-enabled)
/// rather than withdrawing to Windows' own dialog (where re-enabling would unlock the owner behind
/// the native dialog).
pub fn should_reenable_owner_after_write_error(raw_os_error: Option<i32>, withdrew: bool) -> bool {
    if withdrew || raw_os_error == Some(ERROR_PIPE_NOT_CONNECTED.0 as i32) {
        return false;
    }
    matches!(raw_os_error, Some(c) if c == ERROR_BROKEN_PIPE.0 as i32 || c == ERROR_NO_DATA.0 as i32)
}

/// Number of `SendMessageCallbackW` liveness pings whose callbacks have not yet run.
#[cfg(test)]
pub(crate) fn outstanding_pings() -> usize {
    OUTSTANDING_PINGS.load(Ordering::Acquire)
}

/// Picker-side helper: verifies the host DLL has not already fallen back (closed pipe) and sends
/// the optional `Ready` frame (only when `req.ack_version >= 1`). Returns `false` when the host
/// closed the pipe and the picker should close itself without delivering an answer.
pub fn notify_picker_ready(file: &mut std::fs::File, req: &Request, hwnd: isize) -> bool {
    if !pipe_is_open(file) {
        return false;
    }
    crate::proto::send_picker_ready(file, req, hwnd).is_ok()
}

/// The folder this DLL was loaded from (rustyfiles.exe sits next to it).
fn own_dir() -> Option<PathBuf> {
    unsafe {
        let mut m = HMODULE::default();
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(own_dir as *const c_void as *const u16),
            &mut m,
        )
        .ok()?;
        let mut buf = vec![0u16; 32768];
        let n = GetModuleFileNameW(Some(m), &mut buf) as usize;
        if n == 0 {
            return None;
        }
        PathBuf::from(String::from_utf16_lossy(&buf[..n])).parent().map(|p| p.to_path_buf())
    }
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Disconnects the server end of the named pipe on drop so a waking client immediately observes
/// `ERROR_BROKEN_PIPE` instead of showing or answering a second dialog after fallback.
struct PipeDisconnect(Option<HANDLE>);
impl PipeDisconnect {
    fn disarm(&mut self) {
        self.0 = None;
    }
}
impl Drop for PipeDisconnect {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            unsafe {
                let _ = DisconnectNamedPipe(h);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AbortReason {
    StartupAckTimeout,
    ProcessExited,
    WindowHung,
}

struct LivenessState {
    start: Instant,
    expect_ack: bool,
    ack_received: bool,
    ack_timeout: Duration,
    hung_since: Option<Instant>,
    hung_timeout: Duration,
}

impl LivenessState {
    fn new(start: Instant, expect_ack: bool, ack_timeout: Duration, hung_timeout: Duration) -> Self {
        Self { start, expect_ack, ack_received: false, ack_timeout, hung_since: None, hung_timeout }
    }

    fn on_ack(&mut self) {
        self.ack_received = true;
        self.hung_since = None;
    }

    fn check(&mut self, now: Instant, process_exited: bool, window_hung: bool) -> Option<AbortReason> {
        if process_exited {
            return Some(AbortReason::ProcessExited);
        }
        if self.expect_ack && !self.ack_received && now.saturating_duration_since(self.start) >= self.ack_timeout {
            return Some(AbortReason::StartupAckTimeout);
        }
        if self.ack_received {
            if window_hung {
                let since = *self.hung_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= self.hung_timeout {
                    return Some(AbortReason::WindowHung);
                }
            } else {
                // Brief pauses reset the hung timer so only continuous unresponsiveness aborts.
                self.hung_since = None;
            }
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitOutcome {
    Signaled,
    Quit,
    Aborted,
}

/// Waits for `event` while dispatching the thread's messages. `false` on timeout or WM_QUIT.
fn pump_until(event: HANDLE, timeout: Option<Duration>) -> bool {
    let start = Instant::now();
    let poll = timeout.map_or(POLL_INTERVAL, |t| t.min(POLL_INTERVAL));
    pump_until_checked(event, poll, || timeout.is_none_or(|t| start.elapsed() < t)) == WaitOutcome::Signaled
}

/// Waits for `event` while dispatching messages in bounded batches and periodically running `keep_waiting`.
/// Returns `Aborted` if `keep_waiting` returns `false`, or `Quit` on `WM_QUIT`.
fn pump_until_checked(event: HANDLE, poll_interval: Duration, mut keep_waiting: impl FnMut() -> bool) -> WaitOutcome {
    if !keep_waiting() {
        return WaitOutcome::Aborted;
    }
    let mut last_poll = Instant::now();
    loop {
        // Check the event directly before waiting or pumping so a queue that constantly reposts
        // messages to itself can never starve a signaled pipe answer.
        if unsafe { WaitForSingleObject(event, 0) } == WAIT_OBJECT_0 {
            return WaitOutcome::Signaled;
        }
        if last_poll.elapsed() >= poll_interval {
            last_poll = Instant::now();
            if !keep_waiting() {
                return WaitOutcome::Aborted;
            }
        }
        let wait_for = poll_interval.saturating_sub(last_poll.elapsed());
        let ms = wait_for.as_millis().clamp(1, u32::MAX as u128 - 1) as u32;
        let r = unsafe { MsgWaitForMultipleObjectsEx(Some(&[event]), ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
        if r == WAIT_OBJECT_0 {
            return WaitOutcome::Signaled;
        }
        if r == WAIT_TIMEOUT {
            last_poll = Instant::now();
            if !keep_waiting() {
                return WaitOutcome::Aborted;
            }
            continue;
        }
        if r.0 == WAIT_OBJECT_0.0 + 1 {
            let batch_start = Instant::now();
            let mut dispatched = 0usize;
            let mut msg = MSG::default();
            unsafe {
                while dispatched < MAX_MSGS_PER_BATCH && batch_start.elapsed() < MAX_BATCH_TIME {
                    if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        break;
                    }
                    if msg.message == WM_QUIT {
                        // the app is quitting: give the message back and stop waiting
                        PostQuitMessage(msg.wParam.0 as i32);
                        return WaitOutcome::Quit;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                    dispatched += 1;
                }
            }
            continue;
        }
        return WaitOutcome::Aborted;
    }
}

/// Takes back an overlapped operation on `pipe` that is still running, and waits until the system is done with `ov` (and with the
/// buffer it was given). Call it before `ov` or its buffer goes out of scope with the operation unfinished.
///
/// WHY (issue 1126, a private review: "on ConnectNamedPipe timeout or WM_QUIT, pick()/io() return without calling CancelIoEx +
/// GetOverlappedResult(..., true)"). A pending read, write or connect keeps the addresses it was given; returning from the
/// function that owns them on a timeout or on the app's WM_QUIT left the kernel free to write into a stack that was already reused,
/// inside the app that asked for the dialog. Cancelled and waited for, nothing is written after the return.
fn abandon(pipe: HANDLE, ov: &OVERLAPPED) {
    let mut n = 0u32;
    // SAFETY: `ov` is the OVERLAPPED of the operation started on `pipe`; both outlive these two calls, and the wait returns only once
    // the system no longer uses them
    unsafe {
        let _ = CancelIoEx(pipe, Some(ov));
        let _ = GetOverlappedResult(pipe, ov, &mut n, true);
    }
}

/// Overlapped read/write of exactly `buf.len()` bytes, pumping messages and checking liveness meanwhile.
fn io_checked(pipe: HANDLE, event: HANDLE, buf: &mut [u8], write: bool, poll_interval: Duration, keep_waiting: &mut impl FnMut() -> bool) -> bool {
    let mut done = 0usize;
    while done < buf.len() {
        let mut ov = OVERLAPPED { hEvent: event, ..Default::default() };
        let mut n = 0u32;
        let r = unsafe {
            if write {
                WriteFile(pipe, Some(&buf[done..]), Some(&mut n), Some(&mut ov))
            } else {
                ReadFile(pipe, Some(&mut buf[done..]), Some(&mut n), Some(&mut ov))
            }
        };
        match r {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                if pump_until_checked(event, poll_interval, &mut *keep_waiting) != WaitOutcome::Signaled {
                    // (the app is quitting, liveness aborted, or the wait failed: the read or write still holds `ov` and `buf`, see `abandon`)
                    abandon(pipe, &ov);
                    return false;
                }
                if unsafe { GetOverlappedResult(pipe, &ov, &mut n, false) }.is_err() {
                    return false;
                }
            }
            Err(_) => return false,
        }
        if n == 0 {
            return false;
        }
        done += n as usize;
    }
    true
}

fn read_frame_checked(pipe: HANDLE, event: HANDLE, poll_interval: Duration, keep_waiting: &mut impl FnMut() -> bool) -> Option<Vec<u8>> {
    let mut len = [0u8; 4];
    if !io_checked(pipe, event, &mut len, false, poll_interval, keep_waiting) {
        return None;
    }
    let size = u32::from_le_bytes(len) as usize;
    if size > 16 << 20 {
        crate::log(&format!("pick: frame too large ({size} bytes)"));
        return None;
    }
    let mut body = vec![0u8; size];
    if !io_checked(pipe, event, &mut body, false, poll_interval, keep_waiting) {
        return None;
    }
    Some(body)
}

/// 128 bits no other program can guess, for the pipe's name (a private security report: a name of the app's process id and a counter
/// could be guessed, and another program connected first to hand the app a forged answer).
fn unguessable() -> String {
    use std::hash::{BuildHasher, Hasher};
    let half = |salt: u64| {
        // (each RandomState has keys of its own, drawn from the system's random source)
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(salt);
        h.write_u128(Instant::now().elapsed().as_nanos());
        h.finish()
    };
    format!("{:016x}{:016x}", half(1), half(2))
}

fn client_pid_and_image(pipe: HANDLE) -> Option<(u32, Option<Handle>, PathBuf)> {
    let mut pid = 0u32;
    unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) }.ok()?;
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) }
        .or_else(|_| unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        .ok()
        .map(Handle)?;
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
    let img = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
    Some((pid, Some(h), img))
}

fn process_exited(proc_handle: Option<&Handle>) -> bool {
    proc_handle.is_some_and(|h| unsafe { WaitForSingleObject(h.0, 0) } == WAIT_OBJECT_0)
}

/// Un-owns `h` and detaches its thread's input queue from ours. Neither call waits for the other thread.
unsafe fn let_go_window(h: HWND) {
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return;
        }
        SetWindowLongPtrW(h, GWLP_HWNDPARENT, 0);
        let theirs = GetWindowThreadProcessId(h, None);
        if theirs != 0 && theirs != GetCurrentThreadId() {
            let _ = AttachThreadInput(GetCurrentThreadId(), theirs, false);
        }
    }
}

/// Finds every top-level window of `pid` whose owner (`GW_OWNER`) is `owner` (or its root window,
/// because Windows resolves a child owner passed to `GWLP_HWNDPARENT` to its top-level ancestor).
/// `EnumWindows` and `GetWindow(GW_OWNER)` never wait on the other process.
fn owned_top_level_windows(pid: u32, owner: HWND) -> Vec<HWND> {
    if pid == 0 || owner.is_invalid() {
        return Vec::new();
    }
    let owner_root = unsafe { GetAncestor(owner, GA_ROOT) };
    struct Search {
        pid: u32,
        owner: HWND,
        owner_root: HWND,
        found: Vec<HWND>,
    }
    unsafe extern "system" fn visit(h: HWND, lparam: LPARAM) -> windows_core::BOOL {
        let s = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut win_pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut win_pid)) };
        if win_pid == s.pid
            && let Ok(w) = unsafe { GetWindow(h, GW_OWNER) }
            && (w == s.owner || (!s.owner_root.is_invalid() && w == s.owner_root))
        {
            s.found.push(h);
        }
        windows_core::BOOL(1)
    }
    let mut search = Search { pid, owner, owner_root, found: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut search as *mut Search as isize));
    }
    search.found
}

/// Un-owns and detaches every top-level window of `pid` owned by `owner`.
/// Used when giving up without a known picker hwnd (e.g. freeze between `set_owner` and `Ready`, or an older exe).
fn let_go_owned(pid: u32, owner: HWND) -> usize {
    let windows = owned_top_level_windows(pid, owner);
    for &h in &windows {
        unsafe { let_go_window(h) };
    }
    windows.len()
}

/// Tracks in-flight and answered pings for the current thread so late callbacks arriving after a
/// [`Pinger`] is dropped are discarded instead of leaking forever in thread-local storage.
#[derive(Default)]
struct PingBook {
    pending: Vec<usize>,
    answered: Vec<usize>,
}

static OUTSTANDING_PINGS: AtomicUsize = AtomicUsize::new(0);
static MODULE_PINNED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The questions of this thread that a picker window has not yet answered or just answered (see [`Pinger`]).
    /// The callback runs on the thread that asked.
    static PING_BOOK: std::cell::RefCell<PingBook> = std::cell::RefCell::new(PingBook::default());
}

unsafe extern "system" fn pong(_: HWND, _: u32, id: usize, _: LRESULT) {
    OUTSTANDING_PINGS.fetch_sub(1, Ordering::AcqRel);
    let _ = PING_BOOK.try_with(|book| {
        if let Ok(mut book) = book.try_borrow_mut()
            && let Some(pos) = book.pending.iter().position(|p| *p == id)
        {
            book.pending.swap_remove(pos);
            book.answered.push(id);
        }
    });
}

/// Whether the picker's window answers.
///
/// WHY not `IsHungAppWindow` alone: it calls a window hung only when its thread is busy with something else. A thread that is stuck
/// while it waits for messages (Files suspended by Windows or by a tool, tried on 2026-12-31) counts as idle, and the app then waited
/// for ever with its window disabled. So the window is sent an empty message, and the answer comes back to us as a callback: nothing
/// here ever waits for the other process.
struct Pinger {
    asked: Option<usize>,
    hwnd: isize,
}

impl Pinger {
    fn new() -> Self {
        Self { asked: None, hwnd: 0 }
    }

    /// Cuts a picker window that no longer answers loose from the app's own window.
    ///
    /// WHY: the picker is owned by the app's window, and Windows joins the input of two threads whose windows own one another. The
    /// first change of the active window after that (Windows' dialog coming up) waits for the stuck thread, so the app got its
    /// window back but no dialog until Files woke up (tried on 2026-12-31). Neither call waits for the other thread.
    fn let_go(&self, owner: HWND) {
        let h = HWND(self.hwnd as *mut c_void);
        if self.hwnd == 0 || !unsafe { IsWindow(Some(h)) }.as_bool() {
            return;
        }
        let matches_owner = owner.is_invalid()
            || unsafe { GetWindow(h, GW_OWNER) }.ok().is_some_and(|w| {
                let owner_root = unsafe { GetAncestor(owner, GA_ROOT) };
                w == owner || (!owner_root.is_invalid() && w == owner_root)
            });
        if self.asked.is_some() || matches_owner {
            unsafe { let_go_window(h) };
        }
    }

    /// Whether the last question is still open; asks the next one when it is not.
    fn unanswered(&mut self, hwnd: isize) -> bool {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let h = HWND(hwnd as *mut c_void);
        if hwnd == 0 || !unsafe { IsWindow(Some(h)) }.as_bool() {
            return false;
        }
        self.hwnd = hwnd;
        if let Some(id) = self.asked {
            let answered = PING_BOOK.with_borrow_mut(|book| {
                book.answered.iter().position(|a| *a == id).map(|i| book.answered.swap_remove(i)).is_some()
            });
            if !answered {
                return true;
            }
            self.asked = None;
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        PING_BOOK.with_borrow_mut(|book| book.pending.push(id));
        OUTSTANDING_PINGS.fetch_add(1, Ordering::AcqRel);
        // SAFETY: the callback uses no memory of ours but the thread's own list and an atomic counter, and
        // `Drop` pins the module if this callback has still not arrived when `Pinger` goes away.
        match unsafe { SendMessageCallbackW(h, WM_NULL, WPARAM(0), LPARAM(0), Some(pong), id) } {
            Ok(()) => {
                self.asked = Some(id);
                false
            }
            // (a window we may not send to: undo bookkeeping and ask Windows)
            Err(_) => {
                OUTSTANDING_PINGS.fetch_sub(1, Ordering::AcqRel);
                PING_BOOK.with_borrow_mut(|book| {
                    if let Some(pos) = book.pending.iter().position(|p| *p == id) {
                        book.pending.swap_remove(pos);
                    }
                });
                unsafe { IsHungAppWindow(h) }.as_bool()
            }
        }
    }
}

/// Removes `id` from this thread's ping bookkeeping. Returns `true` only when the callback had
/// genuinely not run yet (so the DLL must stay pinned until it can arrive).
fn finish_ping(id: usize) -> bool {
    PING_BOOK.with_borrow_mut(|book| {
        let was_pending = book.pending.iter().position(|x| *x == id).map(|i| book.pending.swap_remove(i)).is_some();
        let was_answered = book.answered.iter().position(|x| *x == id).map(|i| book.answered.swap_remove(i)).is_some();
        was_pending && !was_answered
    })
}

impl Drop for Pinger {
    fn drop(&mut self) {
        let Some(id) = self.asked.take() else { return };
        // Only pin when the callback genuinely has not run yet. Freeing a module from inside its own
        // `SendMessageCallbackW` callback is unsafe (it could unmap the callback's own return address),
        // and spawning a helper thread solely for `FreeLibraryAndExitThread` risks loader-lock deadlocks
        // on DLL teardown, so an unanswered callback pins the DLL once for safety.
        if finish_ping(id) && !MODULE_PINNED.swap(true, Ordering::AcqRel) {
            let mut m = HMODULE::default();
            // SAFETY: the address is one of this module's own functions
            let _ = unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN, PCWSTR(pong as *const () as *const u16), &mut m) };
        }
    }
}

/// Whether two paths name one file. Each is resolved first: Windows gives the client's image with every junction resolved, while the
/// sidecar file keeps the path rustyfiles was started from, and a Scoop install starts it through `scoop\apps\rustyfiles\current`, a
/// junction to the version's folder, so the two spellings never matched and every app got Windows' own dialog (issue 2173).
fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    let plain = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().trim_start_matches(r"\\?\").to_string();
    plain(a).eq_ignore_ascii_case(&plain(b))
}

/// Whether `img` is the Microsoft Store edition's own program: `rustyfiles.exe` in a package of ours under `Program Files\WindowsApps`,
/// a folder only Windows' installer writes. The Store edition starts through its launcher outside the package (crates/rf-launcher,
/// `rustyfiles-open`), whose path is the one in the sidecar file, while the app that answers runs from the package's folder, which
/// changes with every Store update (notes/design/2026-12-16-store-uninstall-safety.md).
fn store_package_exe(img: &std::path::Path) -> bool {
    let Some(pf) = std::env::var_os("ProgramW6432").or_else(|| std::env::var_os("ProgramFiles")) else { return false };
    let prefix = format!(r"{}\WindowsApps\GelenMedya.rustyfiles_", std::path::Path::new(&pf).display()).to_lowercase();
    let img = img.to_string_lossy().trim_start_matches(r"\\?\").to_lowercase();
    img.starts_with(&prefix) && img.ends_with(r"\rustyfiles.exe") && !img.contains(r"\..\")
}

struct ExchangeConfig {
    expect_ack: bool,
    ack_timeout: Duration,
    hung_timeout: Duration,
    poll_interval: Duration,
}

fn exchange_on_pipe(
    pipe: HANDLE,
    event: HANDLE,
    req: &Request,
    cfg: ExchangeConfig,
    is_exited: impl Fn() -> bool,
    is_hung: impl Fn(isize) -> bool,
) -> Option<Response> {
    let mut out = Vec::new();
    let mut tagged = req.clone();
    tagged.ack_version = ACK_VERSION;
    crate::proto::write_msg(&mut out, &tagged).ok()?;
    let mut liveness = LivenessState::new(Instant::now(), cfg.expect_ack, cfg.ack_timeout, cfg.hung_timeout);
    let mut picker_hwnd = 0isize;
    if !io_checked(pipe, event, &mut out, true, cfg.poll_interval, &mut || {
        if let Some(reason) = liveness.check(Instant::now(), is_exited(), is_hung(picker_hwnd)) {
            crate::log(&format!("pick: aborting wait ({reason:?}); falling back to Windows' dialog"));
            return false;
        }
        true
    }) {
        return None;
    }
    loop {
        let body = {
            let hwnd = picker_hwnd;
            let mut keep_waiting = || {
                if let Some(reason) = liveness.check(Instant::now(), is_exited(), is_hung(hwnd)) {
                    crate::log(&format!("pick: aborting wait ({reason:?}); falling back to Windows' dialog"));
                    return false;
                }
                true
            };
            read_frame_checked(pipe, event, cfg.poll_interval, &mut keep_waiting)?
        };
        match parse_pipe_msg(&body) {
            Ok(PipeMsg::Ready(r)) => {
                picker_hwnd = r.hwnd;
                liveness.on_ack();
                crate::log(&format!("pick: picker ready (hwnd {picker_hwnd:#x})"));
            }
            Ok(PipeMsg::Response(resp)) => {
                crate::log(&format!("pick: answer of {} bytes", body.len()));
                return Some(resp);
            }
            Err(e) => {
                crate::log(&format!("pick: invalid message on pipe: {e}"));
                return None;
            }
        }
    }
}

/// Asks rustyfiles. `None`: it couldn't be reached or broke off (the caller shows Windows'
/// own dialog instead).
pub fn pick(req: &Request, owner: HWND) -> Option<Response> {
    static N: AtomicU32 = AtomicU32::new(0);
    let name = format!(r"\\.\pipe\rustyfiles-pick-{}-{}-{}", unsafe { GetCurrentProcessId() }, N.fetch_add(1, Ordering::Relaxed), unguessable());
    // next to the DLL (a dev build), or where the sidecar file says (the registered copy)
    let dir = own_dir()?;
    let exe = Some(dir.join("kimporfiles.exe"))
        .filter(|p| p.exists())
        .or_else(|| Some(dir.join("kimpors-files.exe")).filter(|p| p.exists()))
        .or_else(|| Some(dir.join("rustyfiles.exe")).filter(|p| p.exists()))
        .or_else(|| std::fs::read_to_string(dir.join("rustyfiles-exe.txt")).ok().map(|s| PathBuf::from(s.trim())).filter(|p| p.exists()));
    let Some(exe) = exe else {
        crate::log(&format!("pick: no rustyfiles.exe found from {}", dir.display()));
        return None;
    };
    unsafe {
        let pipe = Handle(
            // (the first and only instance of the name, and not from another PC)
            CreateNamedPipeW(
                &HSTRING::from(name.as_str()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64 << 10,
                64 << 10,
                0,
                None,
            ),
        );
        if pipe.0.is_invalid() {
            return None;
        }
        let event = Handle(CreateEventW(None, true, false, None).ok()?);
        // rustyfiles' window has to come to the front over this app
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let child = match std::process::Command::new(&exe).args(["--pick", &name]).spawn() {
            Ok(c) => c,
            Err(e) => {
                crate::log(&format!("pick: can't start {}: {e}", exe.display()));
                return None;
            }
        };
        let spawned_pid = child.id();

        let mut ov = OVERLAPPED { hEvent: event.0, ..Default::default() };
        match ConnectNamedPipe(pipe.0, Some(&mut ov)) {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                if !pump_until(event.0, Some(CONNECT_TIMEOUT)) {
                    crate::log("pick: rustyfiles didn't connect");
                    // (the connect still holds `ov` on this stack, see `abandon`)
                    abandon(pipe.0, &ov);
                    let_go_owned(spawned_pid, owner);
                    return None;
                }
            }
            Err(_) => {
                let_go_owned(spawned_pid, owner);
                return None;
            }
        }
        let mut disconnect = PipeDisconnect(Some(pipe.0));
        // only rustyfiles itself may answer (a private security report: another program that connected first could hand the app a
        // forged answer)
        let (client_pid, client_proc) = match client_pid_and_image(pipe.0) {
            Some((pid, proc_h, img)) if same_file(&img, &exe) || store_package_exe(&img) => (pid, proc_h),
            other => {
                let img = other.as_ref().map(|(_, _, p)| p.as_path());
                crate::log(&format!("pick: the pipe's other end is not rustyfiles ({img:?}); Windows' dialog instead"));
                return None;
            }
        };
        let cfg = ExchangeConfig {
            expect_ack: client_advertises_ack_v1(client_pid),
            ack_timeout: STARTUP_ACK_TIMEOUT,
            hung_timeout: HUNG_WINDOW_TIMEOUT,
            poll_interval: POLL_INTERVAL,
        };
        let pinger = std::cell::RefCell::new(Pinger::new());
        let resp = exchange_on_pipe(
            pipe.0,
            event.0,
            req,
            cfg,
            || process_exited(client_proc.as_ref()),
            |hwnd| pinger.borrow_mut().unanswered(hwnd),
        );
        if resp.is_some() {
            disconnect.disarm();
        } else {
            // Disconnect first so a waking picker observes ERROR_PIPE_NOT_CONNECTED immediately,
            // then un-own both the acknowledged hwnd (if any) and any top-level window of
            // client_pid still owned by `owner` (covers a freeze between set_owner and Ready,
            // or an older exe that never sent Ready).
            drop(disconnect);
            pinger.borrow().let_go(owner);
            let detached = let_go_owned(client_pid, owner);
            if detached > 0 {
                crate::log(&format!("pick: detached {detached} owned window(s) of pid {client_pid}"));
            }
        }
        resp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same file through a junction (as Scoop's `current` folder is) is the same file; another file is not.
    /// The Store edition's program answers from its package's folder; a look-alike elsewhere does not.
    #[test]
    fn only_rustyfiles_in_our_package_folder_is_the_store_edition() {
        let pf = std::path::PathBuf::from(std::env::var_os("ProgramW6432").or_else(|| std::env::var_os("ProgramFiles")).unwrap());
        let ours = pf.join(r"WindowsApps\GelenMedya.rustyfiles_1.3.0.0_x64__3p6vatfpyx9c6\rustyfiles.exe");
        assert!(super::store_package_exe(&ours));
        assert!(super::store_package_exe(std::path::Path::new(&format!(r"\\?\{}", ours.display()))));
        assert!(!super::store_package_exe(&pf.join(r"WindowsApps\Other.app_1.0.0.0_x64__x\rustyfiles.exe")));
        assert!(!super::store_package_exe(&pf.join(r"WindowsApps\GelenMedya.rustyfiles_1.3.0.0_x64__3p6vatfpyx9c6\other.exe")));
        assert!(!super::store_package_exe(std::path::Path::new(r"C:\Users\x\AppData\Local\WindowsApps\GelenMedya.rustyfiles_1\rustyfiles.exe")));
    }

    #[test]
    fn a_path_through_a_junction_names_the_same_file() {
        let root = std::env::temp_dir().join(format!("rf-dialog-junction-{}", std::process::id()));
        let real = root.join("1.2.1");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("rustyfiles.exe"), b"x").unwrap();
        std::fs::write(real.join("other.exe"), b"y").unwrap();
        let link = root.join("current");
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&real).output().is_ok_and(|o| o.status.success());
        if made {
            assert!(super::same_file(&real.join("rustyfiles.exe"), &link.join("rustyfiles.exe")));
            assert!(!super::same_file(&real.join("other.exe"), &link.join("rustyfiles.exe")));
        }
        let _ = std::fs::remove_dir(&link);
        let _ = std::fs::remove_dir_all(&root);
        assert!(super::same_file(std::path::Path::new(r"C:\Windows\notepad.exe"), std::path::Path::new(r"\\?\c:\windows\NOTEPAD.EXE")));
    }

    /// A window whose thread does not take its messages is noticed, and one that comes back is well again.
    #[test]
    fn a_window_that_does_not_answer_is_noticed() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WINDOW_EX_STYLE, WINDOW_STYLE};
        let (tx, rx) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (done, end) = std::sync::mpsc::channel::<()>();
        let window = std::thread::spawn(move || {
            let h = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), None, WINDOW_STYLE(0), 0, 0, 10, 10, None, None, None, None) }.unwrap();
            tx.send(h.0 as isize).unwrap();
            wait.recv().unwrap(); // (stuck: no message is taken)
            while end.try_recv().is_err() {
                let mut m = MSG::default();
                while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {}
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let hwnd = rx.recv().unwrap();
        let mut p = Pinger::new();
        let pump = || {
            std::thread::sleep(Duration::from_millis(60));
            let mut m = MSG::default();
            while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {}
        };
        assert!(!p.unanswered(hwnd), "only just asked");
        for _ in 0..3 {
            pump();
            assert!(p.unanswered(hwnd), "stuck");
        }
        go.send(()).unwrap();
        for _ in 0..5 {
            pump();
            assert!(!p.unanswered(hwnd), "answers again");
        }
        pump();
        done.send(()).unwrap();
        window.join().unwrap();
        assert!(!p.unanswered(hwnd), "a window that is gone is not a hung one");
    }

    /// A picker tells an app that fell back to Windows' dialog from one that has ended, on real pipes.
    #[test]
    fn a_withdrawn_request_is_not_an_app_that_ended() {
        for withdraw in [true, false] {
            let name = format!(r"\\.\pipe\rustyfiles-pick-test-{}-{withdraw}", unsafe { GetCurrentProcessId() });
            let server = Handle(unsafe { CreateNamedPipeW(&HSTRING::from(name.as_str()), PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT, 1, 4096, 4096, 0, None) });
            assert!(!server.0.is_invalid());
            let client = std::fs::OpenOptions::new().read(true).write(true).open(&name).unwrap();
            assert!(pipe_is_open(&client) && !host_withdrew(&client));
            if withdraw {
                drop(PipeDisconnect(Some(server.0)));
                assert!(host_withdrew(&client));
            }
            drop(server);
            assert!(!pipe_is_open(&client));
            assert_eq!(host_withdrew(&client), withdraw, "after the app's end of the pipe is closed too");
        }
    }

    #[test]
    fn liveness_distinguishes_old_files_ack_timeout_exit_and_continuous_hang() {
        let t0 = Instant::now();
        // Ack-capable Files that never sends Ready times out after ack_timeout.
        let mut s = LivenessState::new(t0, true, Duration::from_secs(10), Duration::from_secs(15));
        assert_eq!(s.check(t0 + Duration::from_secs(9), false, false), None);
        assert_eq!(s.check(t0 + Duration::from_secs(10), false, false), Some(AbortReason::StartupAckTimeout));

        // Older Files (expect_ack == false) never triggers a false startup-ack timeout.
        let mut old = LivenessState::new(t0, false, Duration::from_secs(10), Duration::from_secs(15));
        assert_eq!(old.check(t0 + Duration::from_secs(600), false, false), None);
        assert_eq!(old.check(t0 + Duration::from_secs(600), true, false), Some(AbortReason::ProcessExited));

        // After Ready: healthy user gets no deadline, brief hangs reset, continuous hang aborts.
        let mut active = LivenessState::new(t0, true, Duration::from_secs(10), Duration::from_secs(15));
        active.on_ack();
        assert_eq!(active.check(t0 + Duration::from_secs(3600), false, false), None);
        assert_eq!(active.check(t0 + Duration::from_secs(3601), false, true), None);
        assert_eq!(active.check(t0 + Duration::from_secs(3614), false, true), None);
        assert_eq!(active.check(t0 + Duration::from_secs(3615), false, false), None, "recovery resets hung timer");
        assert_eq!(active.check(t0 + Duration::from_secs(3620), false, true), None);
        assert_eq!(active.check(t0 + Duration::from_secs(3634), false, true), None);
        assert_eq!(active.check(t0 + Duration::from_secs(3635), false, true), Some(AbortReason::WindowHung));
        assert_eq!(active.check(t0 + Duration::from_secs(3636), true, false), Some(AbortReason::ProcessExited));
    }

    fn make_test_pipe() -> (String, Handle, Handle) {
        static N: AtomicU32 = AtomicU32::new(0);
        let name = format!(r"\\.\pipe\rf-dialog-ipc-test-{}-{}-{}", unsafe { GetCurrentProcessId() }, N.fetch_add(1, Ordering::Relaxed), unguessable());
        let pipe = Handle(unsafe {
            CreateNamedPipeW(
                &HSTRING::from(name.as_str()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64 << 10,
                64 << 10,
                0,
                None,
            )
        });
        assert!(!pipe.0.is_invalid());
        let event = Handle(unsafe { CreateEventW(None, true, false, None).unwrap() });
        (name, pipe, event)
    }

    fn connect_test_pipe(pipe: HANDLE, event: HANDLE) {
        let mut ov = OVERLAPPED { hEvent: event, ..Default::default() };
        match unsafe { ConnectNamedPipe(pipe, Some(&mut ov)) } {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                assert!(pump_until(event, Some(Duration::from_secs(5))));
            }
            Err(e) => panic!("ConnectNamedPipe failed: {e}"),
        }
    }

    #[test]
    fn exchange_handles_ack_timeout_hung_window_and_old_files_compat() {
        // 1. Ack-capable stalled client times out and disconnects the pipe so the client sees it closed.
        let (name, pipe, event) = make_test_pipe();
        let (tx, rx) = std::sync::mpsc::channel();
        let client = std::thread::spawn(move || {
            let mut f = std::fs::OpenOptions::new().read(true).write(true).open(&name).unwrap();
            let req: Request = crate::proto::read_msg(&mut f).unwrap();
            assert_eq!(req.ack_version, ACK_VERSION);
            // Stall past the test's ack timeout, then check that the DLL closed the pipe.
            let _ = rx.recv();
            notify_picker_ready(&mut f, &req, 99)
        });
        connect_test_pipe(pipe.0, event.0);
        let mut disconnect = PipeDisconnect(Some(pipe.0));
        let res = exchange_on_pipe(
            pipe.0,
            event.0,
            &Request::default(),
            ExchangeConfig {
                expect_ack: true,
                ack_timeout: Duration::from_millis(120),
                hung_timeout: Duration::from_secs(5),
                poll_interval: Duration::from_millis(25),
            },
            || false,
            |_| false,
        );
        assert!(res.is_none());
        drop(disconnect);
        drop(pipe);
        let _ = tx.send(());
        assert!(!client.join().unwrap(), "waking picker must observe closed pipe and avoid delivering an answer");

        // 2. Older Files (expect_ack == false) waits past ack_timeout without false fallback and delivers Response.
        let (name, pipe, event) = make_test_pipe();
        let client2 = std::thread::spawn(move || {
            let mut f = std::fs::OpenOptions::new().read(true).write(true).open(&name).unwrap();
            let _req: Request = crate::proto::read_msg(&mut f).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            crate::proto::write_msg(&mut f, &Response { ok: true, paths: vec![r"C:\old.txt".into()], filter_index: 1, windows: false }).unwrap();
        });
        connect_test_pipe(pipe.0, event.0);
        let res2 = exchange_on_pipe(
            pipe.0,
            event.0,
            &Request::default(),
            ExchangeConfig {
                expect_ack: false,
                ack_timeout: Duration::from_millis(80),
                hung_timeout: Duration::from_secs(5),
                poll_interval: Duration::from_millis(25),
            },
            || false,
            |_| false,
        );
        assert_eq!(res2.unwrap().paths, vec![r"C:\old.txt".to_string()]);
        client2.join().unwrap();

        // 3. Newer Files sends Ready, then stays continuously hung: aborts cleanly with abandon() safety.
        let (name, pipe, event) = make_test_pipe();
        let (tx3, rx3) = std::sync::mpsc::channel();
        let client3 = std::thread::spawn(move || {
            let mut f = std::fs::OpenOptions::new().read(true).write(true).open(&name).unwrap();
            let req: Request = crate::proto::read_msg(&mut f).unwrap();
            assert!(notify_picker_ready(&mut f, &req, 12345));
            let _ = rx3.recv();
            pipe_is_open(&f)
        });
        connect_test_pipe(pipe.0, event.0);
        disconnect = PipeDisconnect(Some(pipe.0));
        let res3 = exchange_on_pipe(
            pipe.0,
            event.0,
            &Request::default(),
            ExchangeConfig {
                expect_ack: true,
                ack_timeout: Duration::from_secs(5),
                hung_timeout: Duration::from_millis(120),
                poll_interval: Duration::from_millis(25),
            },
            || false,
            |hwnd| hwnd == 12345,
        );
        assert!(res3.is_none());
        drop(disconnect);
        drop(pipe);
        let _ = tx3.send(());
        assert!(!client3.join().unwrap(), "hung picker must see pipe closed after fallback");
    }

    /// Finding 1: when Files freezes between `set_owner` and `Ready`, the DLL has no hwnd yet;
    /// `let_go_owned` finds the owned top-level window(s) and detaches them without waiting on the stuck thread.
    #[test]
    fn let_go_owned_detaches_stuck_window_without_known_hwnd() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_OVERLAPPEDWINDOW};
        let owner = unsafe {
            CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), None, WS_OVERLAPPEDWINDOW, 0, 0, 100, 100, None, None, None, None)
        }
        .unwrap();
        let other_owner = unsafe {
            CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), None, WS_OVERLAPPEDWINDOW, 0, 0, 100, 100, None, None, None, None)
        }
        .unwrap();
        let owner_val = owner.0 as isize;
        let other_val = other_owner.0 as isize;
        let owner_tid = unsafe { GetCurrentThreadId() };

        let (tx, rx) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let picker = unsafe {
                CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), None, WINDOW_STYLE(0), 0, 0, 50, 50, None, None, None, None)
            }
            .unwrap();
            let unrelated = unsafe {
                CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), None, WINDOW_STYLE(0), 0, 0, 50, 50, None, None, None, None)
            }
            .unwrap();
            unsafe {
                SetWindowLongPtrW(picker, GWLP_HWNDPARENT, owner_val);
                SetWindowLongPtrW(unrelated, GWLP_HWNDPARENT, other_val);
                let _ = AttachThreadInput(owner_tid, GetCurrentThreadId(), true);
            }
            tx.send((picker.0 as isize, unrelated.0 as isize)).unwrap();
            // Simulate a frozen picker thread: never pumps messages until released.
            let _ = wait.recv();
        });

        let (picker_val, unrelated_val) = rx.recv().unwrap();
        let picker = HWND(picker_val as *mut c_void);
        let unrelated = HWND(unrelated_val as *mut c_void);
        assert_eq!(unsafe { GetWindow(picker, GW_OWNER) }.ok(), Some(owner));
        assert_eq!(unsafe { GetWindow(unrelated, GW_OWNER) }.ok(), Some(other_owner));

        let detached = let_go_owned(unsafe { GetCurrentProcessId() }, owner);
        assert!(detached >= 1, "must find and detach the owned window of the stuck thread");
        assert!(unsafe { GetWindow(picker, GW_OWNER) }.ok().is_none_or(|w| w.0.is_null()), "stuck picker must be un-owned");
        assert_eq!(unsafe { GetWindow(unrelated, GW_OWNER) }.ok(), Some(other_owner), "unrelated owned window must stay untouched");

        let _ = release.send(());
        worker.join().unwrap();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(owner);
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(other_owner);
        }
    }

    /// Finding 2: a host whose window procedure always reposts another message must not starve
    /// either the pipe event or the timeout inside `pump_until_checked`.
    #[test]
    fn pump_until_checked_does_not_starve_on_reposting_handler() {
        use windows::Win32::System::Threading::SetEvent;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, PostMessageW, RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_USER, WNDCLASSW,
        };
        const WM_REPOST: u32 = WM_USER + 42;
        static STOP: AtomicBool = AtomicBool::new(false);
        static COUNT: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "system" fn repost_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            if msg == WM_REPOST {
                COUNT.fetch_add(1, Ordering::Relaxed);
                if !STOP.load(Ordering::Relaxed) {
                    let _ = unsafe { PostMessageW(Some(h), WM_REPOST, WPARAM(0), LPARAM(0)) };
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(h, msg, wp, lp) }
        }

        let class_name = HSTRING::from(format!("rf-dialog-repost-{}", unsafe { GetCurrentProcessId() }));
        let wc = WNDCLASSW { lpfnWndProc: Some(repost_proc), lpszClassName: PCWSTR(class_name.as_ptr()), ..Default::default() };
        unsafe {
            let _ = RegisterClassW(&wc);
        }
        let h = unsafe {
            CreateWindowExW(WINDOW_EX_STYLE(0), PCWSTR(class_name.as_ptr()), None, WINDOW_STYLE(0), 0, 0, 10, 10, None, None, None, None)
        }
        .unwrap();

        // 1. Event signaled while messages keep reposting: must return Signaled promptly.
        STOP.store(false, Ordering::Relaxed);
        COUNT.store(0, Ordering::Relaxed);
        let event = Handle(unsafe { CreateEventW(None, true, false, None).unwrap() });
        let ev_raw = event.0.0 as isize;
        let signaler = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            unsafe {
                let _ = SetEvent(HANDLE(ev_raw as *mut c_void));
            }
        });
        unsafe {
            let _ = PostMessageW(Some(h), WM_REPOST, WPARAM(0), LPARAM(0));
        }
        let start = Instant::now();
        let outcome = pump_until_checked(event.0, Duration::from_millis(30), || start.elapsed() < Duration::from_secs(2));
        STOP.store(true, Ordering::Relaxed);
        signaler.join().unwrap();
        assert_eq!(outcome, WaitOutcome::Signaled);
        assert!(start.elapsed() < Duration::from_secs(1), "reposting handler starved event: {:?}", start.elapsed());
        assert!(COUNT.load(Ordering::Relaxed) >= 1);

        // 2. Timeout while messages keep reposting: must return Aborted promptly.
        STOP.store(false, Ordering::Relaxed);
        let event2 = Handle(unsafe { CreateEventW(None, true, false, None).unwrap() });
        unsafe {
            let _ = PostMessageW(Some(h), WM_REPOST, WPARAM(0), LPARAM(0));
        }
        let start2 = Instant::now();
        let outcome2 = pump_until_checked(event2.0, Duration::from_millis(30), || start2.elapsed() < Duration::from_millis(120));
        STOP.store(true, Ordering::Relaxed);
        assert_eq!(outcome2, WaitOutcome::Aborted);
        assert!(start2.elapsed() < Duration::from_secs(1), "reposting handler starved timeout: {:?}", start2.elapsed());

        // Drain any trailing repost message and verify WM_QUIT is preserved.
        let mut m = MSG::default();
        while unsafe { PeekMessageW(&mut m, Some(h), 0, 0, PM_REMOVE) }.as_bool() {}
        unsafe {
            PostQuitMessage(77);
        }
        let event3 = Handle(unsafe { CreateEventW(None, true, false, None).unwrap() });
        assert_eq!(pump_until_checked(event3.0, Duration::from_millis(30), || true), WaitOutcome::Quit);
        assert!(unsafe { PeekMessageW(&mut m, None, WM_QUIT, WM_QUIT, PM_REMOVE) }.as_bool());
        assert_eq!(m.wParam.0, 77);
        unsafe {
            let _ = DestroyWindow(h);
        }
    }

    /// Finding 3: on a real pipe write error, a withdrawn host (DisconnectNamedPipe) must never
    /// have its owner re-enabled, while an ended host (handle closed without disconnect) must.
    #[test]
    fn write_error_distinguishes_withdrawn_host_from_ended_host() {
        for withdraw in [true, false] {
            let (name, server, _event) = make_test_pipe();
            let mut client = std::fs::OpenOptions::new().read(true).write(true).open(&name).unwrap();
            if withdraw {
                drop(PipeDisconnect(Some(server.0)));
            } else {
                drop(server);
            }
            let err = crate::proto::write_msg(&mut client, &Response::default()).expect_err("write to disconnected/closed pipe must fail");
            let withdrew = host_withdrew(&client);
            let reenable = should_reenable_owner_after_write_error(err.raw_os_error(), withdrew);
            assert_eq!(withdrew, withdraw, "raw={:?}", err.raw_os_error());
            assert_eq!(reenable, !withdraw, "raw={:?}, withdrew={withdrew}", err.raw_os_error());
        }
        assert!(!should_reenable_owner_after_write_error(Some(5), false), "unrelated error must not blindly re-enable");
    }

    /// Finding 4: late callbacks arriving after `Pinger` is dropped are discarded rather than
    /// leaking ids in `PING_BOOK`, and already-answered pings need no module pin.
    #[test]
    fn pinger_discards_late_pongs_and_cleans_answered_ids() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WINDOW_STYLE};
        let (tx, rx) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let h = unsafe {
                CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), None, WINDOW_STYLE(0), 0, 0, 10, 10, None, None, None, None)
            }
            .unwrap();
            tx.send(h.0 as isize).unwrap();
            wait.recv().unwrap();
            let mut m = MSG::default();
            let end = Instant::now() + Duration::from_millis(200);
            while Instant::now() < end {
                while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {}
                std::thread::sleep(Duration::from_millis(5));
            }
            unsafe {
                let _ = DestroyWindow(h);
            }
        });
        let hwnd = rx.recv().unwrap();

        // 1. Answered before drop: finish_ping returns false (no pin needed) and leaves nothing behind.
        PING_BOOK.with_borrow_mut(|b| {
            b.pending.push(999_001);
            b.answered.push(999_001);
        });
        assert!(!finish_ping(999_001), "already-answered ping must not require pinning");
        let (p_len, a_len) = PING_BOOK.with_borrow(|b| (b.pending.len(), b.answered.len()));
        assert_eq!((p_len, a_len), (0, 0));

        // 2. Dropped while still pending: id is removed from pending, so the late pong is discarded.
        let before = outstanding_pings();
        {
            let mut p = Pinger::new();
            assert!(!p.unanswered(hwnd));
            assert!(outstanding_pings() > before);
        }
        let pending_after_drop = PING_BOOK.with_borrow(|b| b.pending.len());
        assert_eq!(pending_after_drop, 0);

        go.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while outstanding_pings() > before && Instant::now() < deadline {
            let mut m = MSG::default();
            while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {}
            std::thread::sleep(Duration::from_millis(10));
        }
        let (p_after, a_after) = PING_BOOK.with_borrow(|b| (b.pending.len(), b.answered.len()));
        assert_eq!((p_after, a_after), (0, 0), "late pong must not remain in thread-local storage");
        assert_eq!(outstanding_pings(), before, "outstanding ping counter must return to baseline");
        worker.join().unwrap();
    }
}
