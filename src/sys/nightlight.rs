//! Night light. Windows has no API for it, so this edits the same CloudStore record that
//! Settings writes. The format check in `flipped` refuses anything it does not recognise.

use crate::reg;

const KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\CloudStore\\Store\\DefaultAccount\\Current\\default$windows.data.bluelightreduction.bluelightreductionstate\\windows.data.bluelightreduction.bluelightreductionstate";

const ON: u8 = 0x15;
const OFF: u8 = 0x13;

fn is_on(d: &[u8]) -> Option<bool> {
    match (d.first(), d.get(18)) {
        (Some(0x43), Some(&ON)) if d.len() >= 43 && d[23..25] == [0x10, 0x00] => Some(true),
        (Some(0x43), Some(&OFF)) if d.len() >= 41 => Some(false),
        _ => None,
    }
}

/// The record with the active flag inverted and its timestamp advanced.
fn flipped(d: &[u8]) -> Option<Vec<u8>> {
    let mut v = d.to_vec();
    if is_on(d)? {
        v[18] = OFF;
        v.drain(23..25);
    } else {
        v[18] = ON;
        v.splice(23..23, [0x10, 0x00]);
    }
    for b in &mut v[10..15] {
        if *b != 0xff {
            *b += 1;
            break;
        }
    }
    Some(v)
}

pub fn get() -> Option<bool> {
    is_on(&reg::binary(KEY, "Data")?)
}

pub fn toggle() {
    if let Some(v) = reg::binary(KEY, "Data").and_then(|d| flipped(&d)) {
        reg::set_binary(KEY, "Data", &v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flips_there_and_back() {
        let mut off = vec![0u8; 41];
        off[0] = 0x43;
        off[18] = OFF;
        off[23] = 0xd0;
        off[24] = 0x0a;
        let on = flipped(&off).unwrap();
        assert_eq!((on.len(), is_on(&on)), (43, Some(true)));
        let back = flipped(&on).unwrap();
        assert_eq!((back.len(), is_on(&back)), (41, Some(false)));
        assert_eq!(back[15..], off[15..]);
    }

    #[test]
    fn refuses_unknown_data() {
        assert_eq!(flipped(&[]), None);
        assert_eq!(flipped(&[0x43; 60]), None);
    }
}
