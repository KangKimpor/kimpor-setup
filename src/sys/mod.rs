//! Everything the Control Center switches, behind one worker thread.
//!
//! The thread starts on demand and exits after a few idle seconds, so WinRT, audio and media
//! objects are not kept in memory while the panel is closed.

#[allow(non_snake_case)]
pub mod audio;
pub mod brightness;
#[allow(non_snake_case)]
pub mod focus;
pub mod media;
pub mod nightlight;
pub mod power;
pub mod radio;
pub mod theme;

use std::collections::VecDeque;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use windows::Win32::System::Com::*;

pub use audio::Output;
pub use media::{Media, MediaKey};

/// Identifies an optimistic toggle so stale poll replies never flicker over it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ack {
    Wifi,
    Bluetooth,
    Dark,
    Night,
    Focus,
    Mute,
    Media,
    Output,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    /// Read everything (panel opened).
    Refresh,
    /// Read what the bar shows and what decides which tiles Control Center has.
    Glance,
    /// Read only what changes by itself while the panel is open.
    Poll,
    Volume(f32),
    /// Relative change from the volume keys; always unmutes. Zero toggles mute.
    VolumeStep(f32),
    ToggleMute,
    Brightness(f32),
    Bluetooth(bool),
    Wifi(bool),
    Night,
    Focus,
    Dark,
    Media(MediaKey),
    Output(String),
    /// FIFO fence posted immediately after an optimistic toggle finishes on the worker.
    Ack(Ack),
}

pub enum Reply {
    Volume { level: f32, muted: bool, from_keys: bool },
    Outputs(Vec<Output>),
    Brightness(Option<f32>),
    Bluetooth(Option<bool>),
    Wifi(Option<bool>, String),
    /// Just the switch, without a network name.
    WifiOn(Option<bool>),
    Night(Option<bool>),
    Focus(Option<bool>),
    Dark(bool),
    Media(Option<Media>),
    /// The tile for a path is ready, in the clear look or not.
    Tile(String, bool),
    /// The list of installed apps has been made again.
    Apps,
    /// Whether there is something in the Recycle Bin.
    Trash(bool),
    /// First-run pins resolved off the message-loop thread with COM.
    DefaultPins(Vec<String>),
    /// Confirms the preceding optimistic command for this field has completed.
    Ack(Ack),
}

#[derive(Clone)]
pub struct Poster {
    pub tx: Sender<Reply>,
    pub wake: fn(),
}

impl Poster {
    pub fn send(&self, r: Reply) {
        if self.tx.send(r).is_ok() {
            (self.wake)();
        }
    }
}

/// Work for the system thread. The flag says whether a thread is there to take it; it only changes
/// under the lock, so a command can never fall between two threads.
#[derive(Default)]
struct Inbox {
    todo: Mutex<(VecDeque<Cmd>, bool)>,
    more: Condvar,
}

pub struct Worker {
    out: Poster,
    inbox: Arc<Inbox>,
}

impl Worker {
    pub fn new(out: Poster) -> Self {
        Self { out, inbox: Arc::default() }
    }

    pub fn send(&mut self, cmd: Cmd) {
        let mut g = self.inbox.todo.lock().unwrap();
        g.0.push_back(cmd);
        if g.1 {
            self.inbox.more.notify_one();
        } else {
            let (inbox, out) = (self.inbox.clone(), self.out.clone());
            g.1 = std::thread::Builder::new().name("system".into()).stack_size(512 << 10).spawn(move || run(&inbox, out)).is_ok();
        }
    }
}

fn run(inbox: &Inbox, out: Poster) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut state = State::default();
    while let Some(cmd) = next(inbox) {
        state.handle(cmd, &out);
    }
    drop(state);
    unsafe { CoUninitialize() };
}

/// The next command, or `None` after a few idle seconds.
fn next(inbox: &Inbox) -> Option<Cmd> {
    let g = inbox.todo.lock().unwrap();
    let (mut g, _) = inbox.more.wait_timeout_while(g, Duration::from_secs(6), |g| g.0.is_empty()).unwrap();
    coalesce(&mut g.0);
    let cmd = g.0.pop_front();
    g.1 = cmd.is_some();
    cmd
}

/// While a slider is dragged only the newest value matters (even across `Poll` commands).
fn coalesce(q: &mut VecDeque<Cmd>) {
    let mut drop_idx = vec![false; q.len()];
    let mut seen_vol = false;
    let mut seen_bright = false;
    let mut seen_poll = false;
    for i in (0..q.len()).rev() {
        match q[i] {
            Cmd::Volume(_) => {
                if seen_vol {
                    drop_idx[i] = true;
                }
                seen_vol = true;
            }
            Cmd::ToggleMute | Cmd::VolumeStep(_) => seen_vol = false,
            Cmd::Brightness(_) => {
                if seen_bright {
                    drop_idx[i] = true;
                }
                seen_bright = true;
            }
            Cmd::Poll => {
                if seen_poll {
                    drop_idx[i] = true;
                }
                seen_poll = true;
            }
            _ => {}
        }
    }
    let mut i = 0;
    q.retain(|_| {
        let keep = !drop_idx[i];
        i += 1;
        keep
    });
}

#[derive(Default)]
struct State {
    media: media::Player,
}

impl State {
    fn handle(&mut self, cmd: Cmd, out: &Poster) {
        match cmd {
            Cmd::Refresh => {
                out.send(Reply::Dark(theme::is_dark()));
                out.send(Reply::Night(nightlight::get()));
                volume(out, false);
                out.send(Reply::Brightness(brightness::get()));
                out.send(Reply::Focus(focus::get()));
                self.radios(out);
                out.send(Reply::Media(self.media.read(true)));
                out.send(Reply::Outputs(audio::outputs().unwrap_or_default()));
            }
            Cmd::Glance => {
                volume(out, false);
                out.send(Reply::WifiOn(radio::wifi_on()));
                out.send(Reply::Brightness(brightness::get()));
            }
            Cmd::Poll => {
                volume(out, false);
                if let Some(m) = self.media.changed() {
                    out.send(Reply::Media(m));
                }
            }
            Cmd::Volume(v) => {
                let _ = audio::set(v, Some(false));
            }
            Cmd::VolumeStep(d) => {
                if let Ok((v, muted)) = audio::get() {
                    let _ = if d == 0.0 { audio::set(v, Some(!muted)) } else { audio::set(((v + d) * 50.0).round() / 50.0, Some(false)) };
                }
                volume(out, true);
            }
            Cmd::ToggleMute => {
                if let Ok((v, muted)) = audio::get() {
                    let _ = audio::set(v, Some(!muted));
                }
                volume(out, false);
            }
            Cmd::Brightness(v) => brightness::set(v),
            Cmd::Bluetooth(on) => {
                let _ = radio::set(radio::Kind::Bluetooth, on);
                self.radios(out);
            }
            Cmd::Wifi(on) => {
                let _ = radio::set(radio::Kind::Wifi, on);
                self.radios(out);
            }
            Cmd::Night => {
                nightlight::toggle();
                out.send(Reply::Night(nightlight::get()));
            }
            Cmd::Focus => {
                focus::toggle();
                out.send(Reply::Focus(focus::get()));
            }
            Cmd::Dark => {
                theme::set_dark(!theme::is_dark());
                out.send(Reply::Dark(theme::is_dark()));
            }
            Cmd::Media(k) => {
                self.media.press(k);
                std::thread::sleep(Duration::from_millis(120));
                out.send(Reply::Media(self.media.read(false)));
            }
            Cmd::Output(id) => {
                let _ = audio::set_output(&id);
                volume(out, false);
                out.send(Reply::Outputs(audio::outputs().unwrap_or_default()));
            }
            Cmd::Ack(a) => out.send(Reply::Ack(a)),
        }
    }

    fn radios(&self, out: &Poster) {
        let r = radio::get();
        out.send(Reply::Bluetooth(r.bluetooth));
        out.send(Reply::Wifi(r.wifi, radio::network_name()));
    }
}

fn volume(out: &Poster, from_keys: bool) {
    if let Ok((level, muted)) = audio::get() {
        out.send(Reply::Volume { level, muted, from_keys });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesce_keeps_newest_of_a_run_only() {
        let mut q = [Cmd::Volume(0.1), Cmd::Poll, Cmd::Volume(0.2), Cmd::ToggleMute, Cmd::Volume(0.3), Cmd::Brightness(0.5), Cmd::Poll, Cmd::Brightness(0.6)].into();
        coalesce(&mut q);
        assert_eq!(q, [Cmd::Volume(0.2), Cmd::ToggleMute, Cmd::Volume(0.3), Cmd::Poll, Cmd::Brightness(0.6)]);
    }
}
