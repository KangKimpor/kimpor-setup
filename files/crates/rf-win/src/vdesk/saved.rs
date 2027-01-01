//! The desktops' names and order over a restart of the host, in one small text file in the program's settings folder. Nothing about
//! windows is kept: after a restart they are all on the desktop in use.

use std::path::Path;

use super::model::{Desktop, DesktopModel};

const FILE: &str = "virtual-desktops.txt";
const HEAD: &str = "kimpors-desktops 1";
const MAX_DESKTOPS: usize = 100;
const MAX_BYTES: u64 = 64 * 1024;

/// The file's text: the heading, the current desktop's id, then one line with id and name for each desktop, in their order.
pub fn write_out(m: &DesktopModel) -> String {
    let mut out = format!("{HEAD}\ncurrent {}\n", m.current());
    for d in m.desktops() {
        let name: String = d.name.chars().map(|c| if c.is_control() { ' ' } else { c }).take(200).collect();
        out.push_str(&format!("{} {name}\n", d.id));
    }
    out
}

/// `None` for anything that is not exactly such a file.
pub fn read_in(text: &str) -> Option<DesktopModel> {
    let mut lines = text.lines();
    if lines.next()? != HEAD {
        return None;
    }
    let current = lines.next()?.strip_prefix("current ")?.parse().ok()?;
    let mut desktops = Vec::new();
    for l in lines {
        let (id, name) = l.split_once(' ')?;
        // (an id is also a window's mark and the next id is one higher)
        let id = id.parse::<u64>().ok().filter(|id| (1..=u64::from(u32::MAX)).contains(id))?;
        desktops.push(Desktop { id, name: name.to_string() });
    }
    (1..=MAX_DESKTOPS).contains(&desktops.len()).then(|| DesktopModel::from_saved(desktops, current))
}

/// The desktops as they were, or the one plain desktop when there is no usable file.
pub fn load(dir: &Path) -> DesktopModel {
    let path = dir.join(FILE);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_BYTES) {
        return DesktopModel::new();
    }
    std::fs::read_to_string(path).ok().and_then(|t| read_in(&t)).unwrap_or_default()
}

pub fn save(dir: &Path, text: &str) -> std::io::Result<()> {
    let tmp = dir.join(format!("{FILE}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, dir.join(FILE)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_order_and_the_current_desktop_come_back() {
        let mut m = DesktopModel::new();
        let work = m.new_desktop(Some("Work\nand play".into()));
        m.rename_desktop(1, "Bureau d\u{e9}t\u{e9}");
        m.reorder_desktop(work, 0);
        m.switch_to(work);
        let dir = std::env::temp_dir().join(format!("rf-vdesk-saved-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        save(&dir, &write_out(&m)).unwrap();
        let back = load(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(back.desktops().iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["Work and play", "Bureau d\u{e9}t\u{e9}"]);
        assert_eq!(back.current(), work);
    }

    #[test]
    fn a_damaged_file_is_one_plain_desktop() {
        for bad in ["", "x", "kimpors-desktops 1", "kimpors-desktops 1\ncurrent 1\n", "kimpors-desktops 1\ncurrent 1\nx y\n", "kimpors-desktops 1\ncurrent 1\n0 zero\n"] {
            assert!(read_in(bad).is_none(), "{bad:?}");
        }
        let gone = load(Path::new(r"C:\no\such\folder"));
        assert_eq!((gone.desktops().len(), gone.current()), (1, 1));
        // a current desktop that is not in the list: the first one
        assert_eq!(read_in("kimpors-desktops 1\ncurrent 9\n4 A\n5 B\n").unwrap().current(), 4);
    }
}
