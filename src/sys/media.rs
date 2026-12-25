//! "Now Playing" via the system media transport controls.

use crate::icons;
use windows::core::Result;
use windows::Media::Control::*;
use windows::Storage::Streams::*;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MediaKey {
    Previous,
    PlayPause,
    Next,
}

#[derive(Clone)]
pub struct Media {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    /// Square premultiplied BGRA art of `icons::SIZE`; `None` means unchanged or missing.
    pub art: Option<Vec<u8>>,
    pub has_art: bool,
}

#[derive(Default)]
pub struct Player {
    manager: Option<GlobalSystemMediaTransportControlsSessionManager>,
    last: Option<(String, String, bool)>,
}

impl Player {
    fn session(&mut self) -> Option<GlobalSystemMediaTransportControlsSession> {
        if self.manager.is_none() {
            self.manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync().ok()?.join().ok();
        }
        self.manager.as_ref()?.GetCurrentSession().ok()
    }

    fn snapshot(&mut self) -> Option<(String, String, bool, Option<IRandomAccessStreamReference>)> {
        let s = self.session()?;
        let p = s.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
        let playing = s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).is_ok_and(|s| s == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);
        let title = p.Title().map(|t| t.to_string()).unwrap_or_default();
        let artist = p.Artist().map(|t| t.to_string()).unwrap_or_default();
        (!title.is_empty() || !artist.is_empty()).then(|| (title, artist, playing, p.Thumbnail().ok()))
    }

    /// Current track. `force` reloads the artwork even if the track is the same.
    pub fn read(&mut self, force: bool) -> Option<Media> {
        let Some((title, artist, playing, thumb)) = self.snapshot() else {
            self.last = None;
            return None;
        };
        let same = self.last.as_ref().is_some_and(|l| l.0 == title && l.1 == artist);
        let has_art = thumb.is_some();
        let art = if same && !force { None } else { thumb.and_then(|t| artwork(&t).ok()) };
        self.last = Some((title.clone(), artist.clone(), playing));
        Some(Media { title, artist, playing, art, has_art })
    }

    /// `Some(..)` only when something differs from the last read.
    pub fn changed(&mut self) -> Option<Option<Media>> {
        let now = self.snapshot().map(|(t, a, p, _)| (t, a, p));
        if now == self.last {
            return None;
        }
        Some(self.read(false))
    }

    pub fn press(&mut self, key: MediaKey) {
        let Some(s) = self.session() else { return };
        let _ = match key {
            MediaKey::Previous => s.TrySkipPreviousAsync(),
            MediaKey::PlayPause => s.TryTogglePlayPauseAsync(),
            MediaKey::Next => s.TrySkipNextAsync(),
        }
        .and_then(|a| a.join());
    }
}

fn artwork(r: &IRandomAccessStreamReference) -> Result<Vec<u8>> {
    let stream = r.OpenReadAsync()?.join()?;
    let size = stream.Size()?.min(8 << 20) as u32;
    let reader = DataReader::CreateDataReader(&stream)?;
    reader.LoadAsync(size)?.join()?;
    let mut bytes = vec![0u8; reader.UnconsumedBufferLength()? as usize];
    reader.ReadBytes(&mut bytes)?;
    icons::decode_square(&bytes)
}
