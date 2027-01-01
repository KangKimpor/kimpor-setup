//! Wire protocol between the Kimpor's Files shell host and a managed `kimpors-dock.exe --managed <pipe>`.
//!
//! Shared by both binaries with zero external dependencies (`src/` has no serde).
//! Frame format: `[len: u32 LE][tag: u8][payload...]`, where `len = 1 + payload.len()`.

use std::io::{self, Read, Write};

pub const PROTOCOL_VERSION: u32 = 2;
pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;
pub const MAX_TRAY_ICONS: usize = 512;
pub const MAX_WINDOWS: usize = 1024;
pub const MAX_BANDS: usize = 64;
pub const MAX_RECTS: usize = 512;
pub const MAX_STR_LEN: usize = 4096;
pub const MAX_PIXELS_LEN: usize = 512 * 512 * 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtoError {
    Io(String),
    UnexpectedEof,
    FrameTooLarge(usize),
    EmptyFrame,
    UnknownTag(u8),
    VersionMismatch { expected: u32, got: u32 },
    InvalidBool(u8),
    InvalidUtf8,
    InvalidEnum(u8),
    TooManyItems { what: &'static str, count: usize },
    PixelsTooLarge(usize),
    TrailingBytes(usize),
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtoError::Io(e) => write!(f, "pipe io error: {e}"),
            ProtoError::UnexpectedEof => write!(f, "unexpected end of frame"),
            ProtoError::FrameTooLarge(n) => write!(f, "frame too large ({n} bytes)"),
            ProtoError::EmptyFrame => write!(f, "empty frame"),
            ProtoError::UnknownTag(t) => write!(f, "unknown message tag {t}"),
            ProtoError::VersionMismatch { expected, got } => {
                write!(f, "protocol version mismatch: expected {expected}, got {got}")
            }
            ProtoError::InvalidBool(b) => write!(f, "invalid boolean byte {b}"),
            ProtoError::InvalidUtf8 => write!(f, "invalid utf-8 string"),
            ProtoError::InvalidEnum(v) => write!(f, "invalid enum value {v}"),
            ProtoError::TooManyItems { what, count } => write!(f, "too many {what}: {count}"),
            ProtoError::PixelsTooLarge(n) => write!(f, "icon pixel buffer too large ({n} bytes)"),
            ProtoError::TrailingBytes(n) => write!(f, "unexpected {n} trailing bytes in frame"),
        }
    }
}

impl std::error::Error for ProtoError {}

impl From<io::Error> for ProtoError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            ProtoError::UnexpectedEof
        } else {
            ProtoError::Io(e.to_string())
        }
    }
}

/// Checks that the peer speaks [`PROTOCOL_VERSION`].
pub fn check_version(peer: u32) -> Result<(), ProtoError> {
    if peer == PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(ProtoError::VersionMismatch { expected: PROTOCOL_VERSION, got: peer })
    }
}

/// One tray icon as sent from the host to the managed Dock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayIconMsg {
    pub id: u64,
    pub guid: u128,
    pub uid: u32,
    pub owner_exe: String,
    pub width: u32,
    pub height: u32,
    /// Straight-alpha RGBA bytes (`width * height * 4`), empty when no icon image is present.
    pub rgba: Vec<u8>,
    pub tip: String,
    pub visible: bool,
    pub version: u32,
}

/// Key action forwarded from the host's single keyboard hook to the managed Dock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAction {
    Start,
    Search,
    SwitchNext,
    SwitchPrev,
    SwitchCommit,
    SwitchCancel,
    WinA,
    WinN,
    WinNumber(u8),
    VolumeUp,
    VolumeDown,
    VolumeMute,
    FocusTray,
    SwitchClose,
}

/// One top-level window on the current virtual desktop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowEntry {
    pub hwnd: i64,
    pub title: String,
    pub exe: String,
    pub aumid: String,
    pub minimized: bool,
    pub active: bool,
}

/// Host -> managed Dock messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostMsg {
    TraySnapshot { icons: Vec<TrayIconMsg> },
    TrayUpsert { icon: TrayIconMsg },
    TrayRemove { id: u64 },
    KeyAction(KeyAction),
    Windows { list: Vec<WindowEntry> },
    Theme { dark: bool },
    Quit,
}

/// Click / hover event matching `trayhost::clicks` / `tray_strip::ClickKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayClickKind {
    Left,
    LeftDouble,
    Right,
    Middle,
    KeySelect,
    KeyContext,
    HoverIn,
    HoverMove,
    HoverOut,
}

/// Screen edge matching Windows `ABE_*`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BandEdge {
    Left = 0,
    Top = 1,
    Right = 2,
    Bottom = 3,
}

/// A band reservation requested by the managed Dock for one monitor edge (device px).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BandMsg {
    /// Monitor device name (empty string = primary monitor).
    pub monitor: String,
    pub edge: BandEdge,
    pub px: i32,
}

/// Screen-coordinate rectangle (device px) of a drawn tray icon, for balloon placement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IconRectMsg {
    pub id: u64,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Managed Dock -> Host messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DockMsg {
    Hello { version: u32, pid: u32 },
    Ready { version: u32 },
    IconClick { id: u64, kind: TrayClickKind, x: i32, y: i32 },
    IconRects { rects: Vec<IconRectMsg> },
    Bands { bands: Vec<BandMsg> },
    OpenFiles { uri: String },
    /// Periodic life sign sent from the managed Dock's interface thread.
    Alive,
}

/// Cuts `s` to at most `max_bytes` bytes without splitting a UTF-8 character.
pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

// ---------------------------------------------------------------- encoding helpers

struct Writer(Vec<u8>);

impl Writer {
    fn new(tag: u8) -> Self {
        Self(vec![tag])
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u128(&mut self, v: u128) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn str(&mut self, s: &str) {
        let cut = truncate_utf8(s, MAX_STR_LEN);
        let b = cut.as_bytes();
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    fn str_exact(&mut self, s: &str) -> Result<(), ProtoError> {
        let b = s.as_bytes();
        if b.len() > MAX_STR_LEN {
            return Err(ProtoError::TooManyItems { what: "action string bytes", count: b.len() });
        }
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
        Ok(())
    }
    fn pixels(&mut self, b: &[u8]) -> Result<(), ProtoError> {
        if b.len() > MAX_PIXELS_LEN {
            return Err(ProtoError::PixelsTooLarge(b.len()));
        }
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
        Ok(())
    }
    fn tray_icon(&mut self, icon: &TrayIconMsg) -> Result<(), ProtoError> {
        self.u64(icon.id);
        self.u128(icon.guid);
        self.u32(icon.uid);
        self.str(&icon.owner_exe);
        self.u32(icon.width);
        self.u32(icon.height);
        self.pixels(&icon.rgba)?;
        self.str(&icon.tip);
        self.bool(icon.visible);
        self.u32(icon.version);
        Ok(())
    }
    fn finish(self) -> Result<Vec<u8>, ProtoError> {
        if self.0.len() > MAX_FRAME_LEN {
            return Err(ProtoError::FrameTooLarge(self.0.len()));
        }
        Ok(self.0)
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], ProtoError> {
        let end = self.pos.checked_add(n).ok_or(ProtoError::UnexpectedEof)?;
        if end > self.bytes.len() {
            return Err(ProtoError::UnexpectedEof);
        }
        let s = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, ProtoError> {
        Ok(self.take(1)?[0])
    }
    fn bool(&mut self) -> Result<bool, ProtoError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            b => Err(ProtoError::InvalidBool(b)),
        }
    }
    fn u32(&mut self) -> Result<u32, ProtoError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Result<u64, ProtoError> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }
    fn u128(&mut self) -> Result<u128, ProtoError> {
        let b = self.take(16)?;
        let mut arr = [0u8; 16];
        arr.copy_from_slice(b);
        Ok(u128::from_le_bytes(arr))
    }
    fn i32(&mut self) -> Result<i32, ProtoError> {
        let b = self.take(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn i64(&mut self) -> Result<i64, ProtoError> {
        let b = self.take(8)?;
        Ok(i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }
    fn str(&mut self) -> Result<String, ProtoError> {
        let n = self.u32()? as usize;
        if n > MAX_STR_LEN {
            return Err(ProtoError::TooManyItems { what: "string bytes", count: n });
        }
        let b = self.take(n)?;
        std::str::from_utf8(b).map(str::to_string).map_err(|_| ProtoError::InvalidUtf8)
    }
    fn pixels(&mut self) -> Result<Vec<u8>, ProtoError> {
        let n = self.u32()? as usize;
        if n > MAX_PIXELS_LEN {
            return Err(ProtoError::PixelsTooLarge(n));
        }
        Ok(self.take(n)?.to_vec())
    }
    fn tray_icon(&mut self) -> Result<TrayIconMsg, ProtoError> {
        Ok(TrayIconMsg {
            id: self.u64()?,
            guid: self.u128()?,
            uid: self.u32()?,
            owner_exe: self.str()?,
            width: self.u32()?,
            height: self.u32()?,
            rgba: self.pixels()?,
            tip: self.str()?,
            visible: self.bool()?,
            version: self.u32()?,
        })
    }
    fn finish(self) -> Result<(), ProtoError> {
        if self.pos == self.bytes.len() {
            Ok(())
        } else {
            Err(ProtoError::TrailingBytes(self.bytes.len() - self.pos))
        }
    }
}

// ---------------------------------------------------------------- HostMsg codec

impl HostMsg {
    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        match self {
            HostMsg::TraySnapshot { icons } => {
                if icons.len() > MAX_TRAY_ICONS {
                    return Err(ProtoError::TooManyItems { what: "tray icons", count: icons.len() });
                }
                let mut w = Writer::new(1);
                w.u32(icons.len() as u32);
                for icon in icons {
                    w.tray_icon(icon)?;
                }
                w.finish()
            }
            HostMsg::TrayUpsert { icon } => {
                let mut w = Writer::new(2);
                w.tray_icon(icon)?;
                w.finish()
            }
            HostMsg::TrayRemove { id } => {
                let mut w = Writer::new(3);
                w.u64(*id);
                w.finish()
            }
            HostMsg::KeyAction(action) => {
                let mut w = Writer::new(4);
                match *action {
                    KeyAction::Start => w.u8(0),
                    KeyAction::Search => w.u8(1),
                    KeyAction::SwitchNext => w.u8(2),
                    KeyAction::SwitchPrev => w.u8(3),
                    KeyAction::SwitchCommit => w.u8(4),
                    KeyAction::SwitchCancel => w.u8(5),
                    KeyAction::WinA => w.u8(6),
                    KeyAction::WinN => w.u8(7),
                    KeyAction::WinNumber(n) => {
                        w.u8(8);
                        w.u8(n);
                    }
                    KeyAction::VolumeUp => w.u8(9),
                    KeyAction::VolumeDown => w.u8(10),
                    KeyAction::VolumeMute => w.u8(11),
                    KeyAction::FocusTray => w.u8(12),
                    KeyAction::SwitchClose => w.u8(13),
                }
                w.finish()
            }
            HostMsg::Windows { list } => {
                if list.len() > MAX_WINDOWS {
                    return Err(ProtoError::TooManyItems { what: "windows", count: list.len() });
                }
                let mut w = Writer::new(5);
                w.u32(list.len() as u32);
                for win in list {
                    w.i64(win.hwnd);
                    w.str(&win.title);
                    w.str(&win.exe);
                    w.str(&win.aumid);
                    w.bool(win.minimized);
                    w.bool(win.active);
                }
                w.finish()
            }
            HostMsg::Theme { dark } => {
                let mut w = Writer::new(6);
                w.bool(*dark);
                w.finish()
            }
            HostMsg::Quit => Writer::new(7).finish(),
        }
    }

    pub fn decode(frame: &[u8]) -> Result<HostMsg, ProtoError> {
        let mut r = Reader::new(frame);
        let tag = r.u8().map_err(|_| ProtoError::EmptyFrame)?;
        let msg = match tag {
            1 => {
                let n = r.u32()? as usize;
                if n > MAX_TRAY_ICONS {
                    return Err(ProtoError::TooManyItems { what: "tray icons", count: n });
                }
                let mut icons = Vec::with_capacity(n);
                for _ in 0..n {
                    icons.push(r.tray_icon()?);
                }
                HostMsg::TraySnapshot { icons }
            }
            2 => HostMsg::TrayUpsert { icon: r.tray_icon()? },
            3 => HostMsg::TrayRemove { id: r.u64()? },
            4 => {
                let kind = match r.u8()? {
                    0 => KeyAction::Start,
                    1 => KeyAction::Search,
                    2 => KeyAction::SwitchNext,
                    3 => KeyAction::SwitchPrev,
                    4 => KeyAction::SwitchCommit,
                    5 => KeyAction::SwitchCancel,
                    6 => KeyAction::WinA,
                    7 => KeyAction::WinN,
                    8 => KeyAction::WinNumber(r.u8()?),
                    9 => KeyAction::VolumeUp,
                    10 => KeyAction::VolumeDown,
                    11 => KeyAction::VolumeMute,
                    12 => KeyAction::FocusTray,
                    13 => KeyAction::SwitchClose,
                    v => return Err(ProtoError::InvalidEnum(v)),
                };
                HostMsg::KeyAction(kind)
            }
            5 => {
                let n = r.u32()? as usize;
                if n > MAX_WINDOWS {
                    return Err(ProtoError::TooManyItems { what: "windows", count: n });
                }
                let mut list = Vec::with_capacity(n);
                for _ in 0..n {
                    list.push(WindowEntry {
                        hwnd: r.i64()?,
                        title: r.str()?,
                        exe: r.str()?,
                        aumid: r.str()?,
                        minimized: r.bool()?,
                        active: r.bool()?,
                    });
                }
                HostMsg::Windows { list }
            }
            6 => HostMsg::Theme { dark: r.bool()? },
            7 => HostMsg::Quit,
            other => return Err(ProtoError::UnknownTag(other)),
        };
        r.finish()?;
        Ok(msg)
    }
}

// ---------------------------------------------------------------- DockMsg codec

impl DockMsg {
    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        match self {
            DockMsg::Hello { version, pid } => {
                let mut w = Writer::new(1);
                w.u32(*version);
                w.u32(*pid);
                w.finish()
            }
            DockMsg::Ready { version } => {
                let mut w = Writer::new(2);
                w.u32(*version);
                w.finish()
            }
            DockMsg::IconClick { id, kind, x, y } => {
                let mut w = Writer::new(3);
                w.u64(*id);
                w.u8(match kind {
                    TrayClickKind::Left => 0,
                    TrayClickKind::LeftDouble => 1,
                    TrayClickKind::Right => 2,
                    TrayClickKind::Middle => 3,
                    TrayClickKind::KeySelect => 4,
                    TrayClickKind::KeyContext => 5,
                    TrayClickKind::HoverIn => 6,
                    TrayClickKind::HoverMove => 7,
                    TrayClickKind::HoverOut => 8,
                });
                w.i32(*x);
                w.i32(*y);
                w.finish()
            }
            DockMsg::IconRects { rects } => {
                if rects.len() > MAX_RECTS {
                    return Err(ProtoError::TooManyItems { what: "icon rects", count: rects.len() });
                }
                let mut w = Writer::new(4);
                w.u32(rects.len() as u32);
                for rect in rects {
                    w.u64(rect.id);
                    w.i32(rect.left);
                    w.i32(rect.top);
                    w.i32(rect.right);
                    w.i32(rect.bottom);
                }
                w.finish()
            }
            DockMsg::Bands { bands } => {
                if bands.len() > MAX_BANDS {
                    return Err(ProtoError::TooManyItems { what: "bands", count: bands.len() });
                }
                let mut w = Writer::new(5);
                w.u32(bands.len() as u32);
                for band in bands {
                    w.str(&band.monitor);
                    w.u8(band.edge as u8);
                    w.i32(band.px);
                }
                w.finish()
            }
            DockMsg::OpenFiles { uri } => {
                let mut w = Writer::new(6);
                w.str_exact(uri)?;
                w.finish()
            }
            DockMsg::Alive => Writer::new(7).finish(),
        }
    }

    pub fn decode(frame: &[u8]) -> Result<DockMsg, ProtoError> {
        let mut r = Reader::new(frame);
        let tag = r.u8().map_err(|_| ProtoError::EmptyFrame)?;
        let msg = match tag {
            1 => DockMsg::Hello { version: r.u32()?, pid: r.u32()? },
            2 => DockMsg::Ready { version: r.u32()? },
            3 => {
                let id = r.u64()?;
                let kind = match r.u8()? {
                    0 => TrayClickKind::Left,
                    1 => TrayClickKind::LeftDouble,
                    2 => TrayClickKind::Right,
                    3 => TrayClickKind::Middle,
                    4 => TrayClickKind::KeySelect,
                    5 => TrayClickKind::KeyContext,
                    6 => TrayClickKind::HoverIn,
                    7 => TrayClickKind::HoverMove,
                    8 => TrayClickKind::HoverOut,
                    v => return Err(ProtoError::InvalidEnum(v)),
                };
                DockMsg::IconClick { id, kind, x: r.i32()?, y: r.i32()? }
            }
            4 => {
                let n = r.u32()? as usize;
                if n > MAX_RECTS {
                    return Err(ProtoError::TooManyItems { what: "icon rects", count: n });
                }
                let mut rects = Vec::with_capacity(n);
                for _ in 0..n {
                    rects.push(IconRectMsg {
                        id: r.u64()?,
                        left: r.i32()?,
                        top: r.i32()?,
                        right: r.i32()?,
                        bottom: r.i32()?,
                    });
                }
                DockMsg::IconRects { rects }
            }
            5 => {
                let n = r.u32()? as usize;
                if n > MAX_BANDS {
                    return Err(ProtoError::TooManyItems { what: "bands", count: n });
                }
                let mut bands = Vec::with_capacity(n);
                for _ in 0..n {
                    let monitor = r.str()?;
                    let edge = match r.u8()? {
                        0 => BandEdge::Left,
                        1 => BandEdge::Top,
                        2 => BandEdge::Right,
                        3 => BandEdge::Bottom,
                        v => return Err(ProtoError::InvalidEnum(v)),
                    };
                    bands.push(BandMsg { monitor, edge, px: r.i32()? });
                }
                DockMsg::Bands { bands }
            }
            6 => DockMsg::OpenFiles { uri: r.str()? },
            7 => DockMsg::Alive,
            other => return Err(ProtoError::UnknownTag(other)),
        };
        r.finish()?;
        Ok(msg)
    }
}

// ---------------------------------------------------------------- length-prefixed framing

pub fn write_frame<W: Write>(w: &mut W, payload: &[u8]) -> Result<(), ProtoError> {
    if payload.is_empty() {
        return Err(ProtoError::EmptyFrame);
    }
    if payload.len() > MAX_FRAME_LEN {
        return Err(ProtoError::FrameTooLarge(payload.len()));
    }
    w.write_all(&(payload.len() as u32).to_le_bytes())?;
    w.write_all(payload)?;
    w.flush()?;
    Ok(())
}

pub fn read_frame<R: Read>(r: &mut R) -> Result<Vec<u8>, ProtoError> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf)?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 {
        return Err(ProtoError::EmptyFrame);
    }
    if len > MAX_FRAME_LEN {
        return Err(ProtoError::FrameTooLarge(len));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

pub fn write_host_msg<W: Write>(w: &mut W, msg: &HostMsg) -> Result<(), ProtoError> {
    write_frame(w, &msg.encode()?)
}

pub fn read_host_msg<R: Read>(r: &mut R) -> Result<HostMsg, ProtoError> {
    HostMsg::decode(&read_frame(r)?)
}

pub fn write_dock_msg<W: Write>(w: &mut W, msg: &DockMsg) -> Result<(), ProtoError> {
    write_frame(w, &msg.encode()?)
}

pub fn read_dock_msg<R: Read>(r: &mut R) -> Result<DockMsg, ProtoError> {
    DockMsg::decode(&read_frame(r)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_icon(id: u64) -> TrayIconMsg {
        TrayIconMsg {
            id,
            guid: 0x7820_AE73_23E3_4229_82C1_E41C_B67D_5B9C,
            uid: 7,
            owner_exe: "app.exe".into(),
            width: 2,
            height: 2,
            rgba: vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128],
            tip: "Test icon".into(),
            visible: true,
            version: 4,
        }
    }

    #[test]
    fn host_messages_round_trip() {
        let messages = vec![
            HostMsg::TraySnapshot { icons: vec![sample_icon(1), sample_icon(2)] },
            HostMsg::TrayUpsert { icon: sample_icon(99) },
            HostMsg::TrayRemove { id: 42 },
            HostMsg::KeyAction(KeyAction::Start),
            HostMsg::KeyAction(KeyAction::Search),
            HostMsg::KeyAction(KeyAction::SwitchNext),
            HostMsg::KeyAction(KeyAction::SwitchPrev),
            HostMsg::KeyAction(KeyAction::SwitchCommit),
            HostMsg::KeyAction(KeyAction::SwitchCancel),
            HostMsg::KeyAction(KeyAction::WinA),
            HostMsg::KeyAction(KeyAction::WinN),
            HostMsg::KeyAction(KeyAction::WinNumber(5)),
            HostMsg::KeyAction(KeyAction::VolumeUp),
            HostMsg::KeyAction(KeyAction::VolumeDown),
            HostMsg::KeyAction(KeyAction::VolumeMute),
            HostMsg::KeyAction(KeyAction::FocusTray),
            HostMsg::KeyAction(KeyAction::SwitchClose),
            HostMsg::Windows {
                list: vec![WindowEntry {
                    hwnd: 0x123456,
                    title: "Notepad".into(),
                    exe: r"C:\Windows\notepad.exe".into(),
                    aumid: String::new(),
                    minimized: false,
                    active: true,
                }],
            },
            HostMsg::Theme { dark: true },
            HostMsg::Theme { dark: false },
            HostMsg::Quit,
        ];
        let mut wire = Vec::new();
        for msg in &messages {
            write_host_msg(&mut wire, msg).unwrap();
        }
        let mut cur = io::Cursor::new(wire);
        for expected in &messages {
            assert_eq!(&read_host_msg(&mut cur).unwrap(), expected);
        }
    }

    #[test]
    fn dock_messages_round_trip() {
        let messages = vec![
            DockMsg::Hello { version: PROTOCOL_VERSION, pid: 1234 },
            DockMsg::Ready { version: PROTOCOL_VERSION },
            DockMsg::IconClick { id: 7, kind: TrayClickKind::Right, x: 100, y: 20 },
            DockMsg::IconClick { id: 8, kind: TrayClickKind::HoverIn, x: -50, y: 0 },
            DockMsg::IconRects {
                rects: vec![IconRectMsg { id: 7, left: 10, top: 20, right: 26, bottom: 36 }],
            },
            DockMsg::Bands {
                bands: vec![
                    BandMsg { monitor: String::new(), edge: BandEdge::Top, px: 30 },
                    BandMsg { monitor: r"\\.\DISPLAY2".into(), edge: BandEdge::Bottom, px: 76 },
                ],
            },
            DockMsg::OpenFiles { uri: "shell:MyComputerFolder".into() },
            DockMsg::Alive,
        ];
        let mut wire = Vec::new();
        for msg in &messages {
            write_dock_msg(&mut wire, msg).unwrap();
        }
        let mut cur = io::Cursor::new(wire);
        for expected in &messages {
            assert_eq!(&read_dock_msg(&mut cur).unwrap(), expected);
        }
    }

    #[test]
    fn version_mismatch_and_bad_frames_are_rejected() {
        assert!(check_version(PROTOCOL_VERSION).is_ok());
        assert_eq!(
            check_version(PROTOCOL_VERSION + 1),
            Err(ProtoError::VersionMismatch { expected: PROTOCOL_VERSION, got: PROTOCOL_VERSION + 1 })
        );
        assert_eq!(HostMsg::decode(&[]), Err(ProtoError::EmptyFrame));
        assert_eq!(DockMsg::decode(&[99]), Err(ProtoError::UnknownTag(99)));
        assert_eq!(HostMsg::decode(&[7, 0]), Err(ProtoError::TrailingBytes(1)));
        assert_eq!(HostMsg::decode(&[6, 2]), Err(ProtoError::InvalidBool(2)));
        let mut huge = Vec::new();
        huge.extend_from_slice(&((MAX_FRAME_LEN as u32) + 1).to_le_bytes());
        assert!(matches!(read_frame(&mut io::Cursor::new(huge)), Err(ProtoError::FrameTooLarge(_))));
        assert!(matches!(read_frame(&mut io::Cursor::new(vec![0, 0, 0, 0])), Err(ProtoError::EmptyFrame)));
        assert!(matches!(read_frame(&mut io::Cursor::new(vec![5, 0, 0, 0, 1, 2])), Err(ProtoError::UnexpectedEof)));
    }

    #[test]
    fn utf8_truncation_respects_char_boundaries_and_long_actions_are_refused() {
        let emoji = "a😀b"; // 1 + 4 + 1 bytes
        assert_eq!(truncate_utf8(emoji, 1), "a");
        assert_eq!(truncate_utf8(emoji, 2), "a");
        assert_eq!(truncate_utf8(emoji, 4), "a");
        assert_eq!(truncate_utf8(emoji, 5), "a😀");
        assert_eq!(truncate_utf8(emoji, 6), emoji);
        let too_long = "x".repeat(MAX_STR_LEN + 1);
        assert!(matches!(
            DockMsg::OpenFiles { uri: too_long }.encode(),
            Err(ProtoError::TooManyItems { .. })
        ));
    }
}
