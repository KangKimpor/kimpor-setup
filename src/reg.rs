//! Small HKEY_CURRENT_USER helpers.

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::System::Registry::*;

fn read(key: &str, name: &str, kind: REG_ROUTINE_FLAGS) -> Option<Vec<u8>> {
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    unsafe {
        let mut n = 0u32;
        RegGetValueW(HKEY_CURRENT_USER, &key, &name, kind, None, None, Some(&mut n)).ok().ok()?;
        let mut buf = vec![0u8; n as usize];
        RegGetValueW(HKEY_CURRENT_USER, &key, &name, kind, None, Some(buf.as_mut_ptr().cast()), Some(&mut n)).ok().ok()?;
        buf.truncate(n as usize);
        Some(buf)
    }
}

fn write(key: &str, name: &str, kind: REG_VALUE_TYPE, data: &[u8]) {
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    unsafe {
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &key, &name, kind.0, Some(data.as_ptr().cast()), data.len() as u32);
    }
}

pub fn dword(key: &str, name: &str) -> Option<u32> {
    read(key, name, RRF_RT_REG_DWORD)?.try_into().ok().map(u32::from_le_bytes)
}

/// The same for all users of the PC.
pub fn machine(key: &str, name: &str) -> Option<u32> {
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    let (mut v, mut n) = (0u32, 4u32);
    unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, &key, &name, RRF_RT_REG_DWORD, None, Some((&mut v as *mut u32).cast()), Some(&mut n)) }.ok().ok()?;
    Some(v)
}

pub fn set_dword(key: &str, name: &str, v: u32) {
    write(key, name, REG_DWORD, &v.to_le_bytes());
}

pub fn binary(key: &str, name: &str) -> Option<Vec<u8>> {
    read(key, name, RRF_RT_REG_BINARY)
}

pub fn set_binary(key: &str, name: &str, v: &[u8]) {
    write(key, name, REG_BINARY, v);
}

pub fn exists(key: &str, name: &str) -> bool {
    read(key, name, RRF_RT_ANY).is_some()
}

pub fn string(key: &str, name: &str) -> Option<String> {
    let bytes = read(key, name, RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ)?;
    if bytes.len() % 2 != 0 {
        return None;
    }
    let words: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let end = words.iter().position(|&w| w == 0).unwrap_or(words.len());
    Some(String::from_utf16_lossy(&words[..end]))
}

pub fn set_string(key: &str, name: &str, v: &str) {
    let wide: Vec<u8> = v.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    write(key, name, REG_SZ, &wide);
}

pub fn delete(key: &str, name: &str) {
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &key, PCWSTR(name.as_ptr()));
    }
}
