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

use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;
use windows::Win32::System::Com::*;

pub use audio::Output;
pub use media::{Media, MediaKey};

#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    /// Read everything (panel opened).
    Refresh,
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
}

pub enum Reply {
    Volume { level: f32, muted: bool, from_keys: bool },
    Outputs(Vec<Output>),
    Brightness(Option<f32>),
    Bluetooth(Option<bool>),
    Wifi(Option<bool>, String),
    Night(Option<bool>),
    Focus(Option<bool>),
    Dark(bool),
    Media(Option<Media>),
    Icon(String, Option<Vec<u8>>),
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

pub struct Worker {
    out: Poster,
    tx: Option<Sender<Cmd>>,
}

impl Worker {
    pub fn new(out: Poster) -> Self {
        Self { out, tx: None }
    }

    pub fn send(&mut self, cmd: Cmd) {
        let cmd = match &self.tx {
            Some(tx) => match tx.send(cmd) {
                Ok(()) => return,
                Err(e) => e.0, // the previous thread idled out
            },
            None => cmd,
        };
        let (tx, rx) = channel();
        let _ = tx.send(cmd);
        let out = self.out.clone();
        if std::thread::Builder::new().name("system".into()).stack_size(512 << 10).spawn(move || run(rx, out)).is_ok() {
            self.tx = Some(tx);
        }
    }
}

fn run(rx: Receiver<Cmd>, out: Poster) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut state = State::default();
    let mut queue = std::collections::VecDeque::new();
    loop {
        if queue.is_empty() {
            match rx.recv_timeout(Duration::from_secs(6)) {
                Ok(c) => queue.push_back(c),
                // The channel stays open for the last instant between timeout and drop; Worker::send
                // notices the closed receiver and starts a fresh thread.
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
            }
        }
        queue.extend(rx.try_iter());
        coalesce(&mut queue);
        if let Some(cmd) = queue.pop_front() {
            state.handle(cmd, &out);
        }
    }
    drop(state);
    // Commands that raced with the timeout still count.
    let late: Vec<Cmd> = rx.try_iter().collect();
    if !late.is_empty() {
        let mut state = State::default();
        late.into_iter().for_each(|c| state.handle(c, &out));
    }
    unsafe { CoUninitialize() };
}

/// While a slider is dragged only the newest value matters.
fn coalesce(q: &mut std::collections::VecDeque<Cmd>) {
    let mut i = 0;
    while i + 1 < q.len() {
        let stale = matches!(
            (&q[i], &q[i + 1]),
            (Cmd::Volume(_), Cmd::Volume(_)) | (Cmd::Brightness(_), Cmd::Brightness(_)) | (Cmd::Poll, Cmd::Poll)
        );
        if stale {
            q.remove(i);
        } else {
            i += 1;
        }
    }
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
        let mut q = [Cmd::Volume(0.1), Cmd::Volume(0.2), Cmd::ToggleMute, Cmd::Volume(0.3), Cmd::Brightness(0.5), Cmd::Brightness(0.6)].into();
        coalesce(&mut q);
        assert_eq!(q, [Cmd::Volume(0.2), Cmd::ToggleMute, Cmd::Volume(0.3), Cmd::Brightness(0.6)]);
    }
}
