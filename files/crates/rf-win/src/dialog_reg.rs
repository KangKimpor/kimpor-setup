//! "rustyfiles in Open / Save dialogs": registers rustyfiles_dialog.dll (crates/rf-dialog) as the
//! COM server of Windows' FileOpenDialog and FileSaveDialog classes, per user (HKCU, no admin).
//! Apps running as administrator don't read per-user COM registrations and keep Windows' own
//! dialog; so do 32-bit apps (nothing is registered under WOW6432Node).

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
use windows_registry::CURRENT_USER;

pub const CLASSES: &str = r"Software\Classes";
pub const DLL_NAME: &str = "kimpors_files_dialog.dll";
const CLSIDS: [&str; 2] = ["{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}", "{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}"];

#[derive(Debug, Clone, PartialEq, Eq)]
enum Owner {
    Absent,
    Ours(String),
    Other(String),
}

fn server_key(classes_root: &str, clsid: &str) -> String {
    format!(r"{classes_root}\CLSID\{clsid}\InprocServer32")
}

fn registered(classes_root: &str, clsid: &str) -> Option<String> {
    CURRENT_USER.open(server_key(classes_root, clsid)).and_then(|k| k.get_string("")).ok()
}

fn ours(path: &str) -> bool {
    std::path::Path::new(path).file_name().is_some_and(|n| n.eq_ignore_ascii_case(DLL_NAME))
}

fn owner_of(classes_root: &str, clsid: &str) -> Owner {
    match registered(classes_root, clsid) {
        None => Owner::Absent,
        Some(p) if ours(&p) => Owner::Ours(p),
        Some(p) => Owner::Other(p),
    }
}

fn is_not_found_code(code: windows::core::HRESULT) -> bool {
    code == ERROR_FILE_NOT_FOUND.to_hresult() || code == ERROR_PATH_NOT_FOUND.to_hresult()
}

fn write_clsid(classes_root: &str, clsid: &str, dll: &str) -> anyhow::Result<()> {
    let k = CURRENT_USER.create(server_key(classes_root, clsid))?;
    k.set_string("", dll)?;
    k.set_string("ThreadingModel", "Apartment")?;
    let got = registered(classes_root, clsid);
    anyhow::ensure!(
        got.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(dll)),
        "verification failed for {clsid}: expected {dll}, got {got:?}"
    );
    Ok(())
}

/// Points both classes at `dll`. Never overwrites another program's COM registration:
/// ownership is checked before starting and re-read immediately before each class write.
/// If any write or verification fails, everything this call touched is rolled back to its
/// previous state (an older registration of ours is restored, an absent class is removed,
/// and a foreign registration is never touched).
pub fn enable(dll: &str, classes_root: &str) -> anyhow::Result<()> {
    enable_with(dll, classes_root, |root, clsid| owner_of(root, clsid), write_clsid, remove_clsid)
}

fn remove_clsid(classes_root: &str, clsid: &str) -> anyhow::Result<()> {
    let key = format!(r"{classes_root}\CLSID\{clsid}");
    match CURRENT_USER.remove_tree(&key) {
        Ok(()) => Ok(()),
        Err(e) if is_not_found_code(e.code()) => Ok(()),
        Err(e) => Err(anyhow::Error::new(e)),
    }
}

fn enable_with(
    dll: &str,
    classes_root: &str,
    read_owner: impl Fn(&str, &str) -> Owner,
    write_fn: impl Fn(&str, &str, &str) -> anyhow::Result<()>,
    remove_fn: impl Fn(&str, &str) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    anyhow::ensure!(std::path::Path::new(dll).exists(), "{dll} not found");
    let mut prev: Vec<(&str, Owner)> = Vec::with_capacity(CLSIDS.len());
    for c in CLSIDS {
        let owner = read_owner(classes_root, c);
        if let Owner::Other(other) = owner {
            anyhow::bail!("another program owns {c} ({other})");
        }
        prev.push((c, owner));
    }

    let rollback = |attempted: &[(&str, &Owner)]| {
        for (c, old) in attempted.iter().rev() {
            // Re-read real ownership before rolling back so a concurrent foreign claim is never overwritten or deleted.
            match owner_of(classes_root, c) {
                // Leave foreign claims alone, and do not resurrect a key that was deleted concurrently.
                Owner::Other(_) | Owner::Absent => continue,
                Owner::Ours(cur) => match old {
                    Owner::Ours(old_path) => {
                        if !cur.eq_ignore_ascii_case(old_path) {
                            let _ = write_fn(classes_root, c, old_path);
                        }
                    }
                    Owner::Absent => {
                        let _ = remove_fn(classes_root, c);
                    }
                    Owner::Other(_) => {}
                },
            }
        }
    };

    let mut attempted: Vec<(&str, &Owner)> = Vec::with_capacity(CLSIDS.len());
    for (c, old) in &prev {
        // Re-read immediately before writing so a concurrent foreign installer is never overwritten.
        if let Owner::Other(other) = read_owner(classes_root, c) {
            rollback(&attempted);
            anyhow::bail!("another program took ownership of {c} ({other})");
        }
        // Push before calling write_fn so even a partial write that returns Err gets rolled back.
        attempted.push((c, old));
        if let Err(e) = write_fn(classes_root, c, dll) {
            rollback(&attempted);
            return Err(e);
        }
    }
    for c in CLSIDS {
        match read_owner(classes_root, c) {
            Owner::Ours(p) if p.eq_ignore_ascii_case(dll) => {}
            other => {
                rollback(&attempted);
                anyhow::bail!("registration verification failed for {c}: expected {dll}, got {other:?}");
            }
        }
    }
    Ok(())
}

/// Removes our registrations (Windows' own dialog comes back); someone else's stays.
/// "Not found" counts as success, but any other error or surviving registration of ours returns `Err`.
pub fn disable(classes_root: &str) -> anyhow::Result<()> {
    disable_with(classes_root, |key| {
        match CURRENT_USER.remove_tree(key) {
            Ok(()) => Ok(()),
            Err(e) if is_not_found_code(e.code()) => Ok(()),
            Err(e) => Err(anyhow::Error::new(e)),
        }
    })
}

fn disable_with(
    classes_root: &str,
    mut remove_fn: impl FnMut(&str) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mut first_err: Option<anyhow::Error> = None;
    for c in CLSIDS {
        if registered(classes_root, c).is_some_and(|p| ours(&p)) {
            let key = format!(r"{classes_root}\CLSID\{c}");
            if let Err(e) = remove_fn(&key)
                && first_err.is_none()
            {
                first_err = Some(e);
            }
        }
    }
    let remaining: Vec<&str> = CLSIDS
        .into_iter()
        .filter(|c| registered(classes_root, c).is_some_and(|p| ours(&p)))
        .collect();
    if !remaining.is_empty() {
        let list = remaining.join(", ");
        return match first_err {
            Some(e) => Err(e.context(format!("file dialog registration still active for {list}"))),
            None => Err(anyhow::anyhow!("file dialog registration still active for {list}")),
        };
    }
    Ok(())
}

/// The DLL paths the two classes are registered with now (ours or someone else's).
pub fn registered_paths(classes_root: &str) -> Vec<String> {
    CLSIDS.iter().filter_map(|c| registered(classes_root, c)).collect()
}

/// Our active CLSID registrations as `(clsid, dll_path)`. Foreign classes are omitted.
pub fn our_registrations(classes_root: &str) -> Vec<(&'static str, String)> {
    CLSIDS
        .iter()
        .filter_map(|&c| match registered(classes_root, c) {
            Some(p) if ours(&p) => Some((c, p)),
            _ => None,
        })
        .collect()
}

/// Whether either class is registered with our DLL (working or not).
pub fn any_ours(classes_root: &str) -> bool {
    CLSIDS.iter().any(|c| registered(classes_root, c).is_some_and(|p| ours(&p)))
}

/// Whether either class is registered to a COM server other than our DLL.
pub fn any_other(classes_root: &str) -> bool {
    CLSIDS.iter().any(|c| registered(classes_root, c).is_some_and(|p| !ours(&p)))
}

/// Whether either class is registered with our DLL whose file no longer exists.
pub fn any_dangling(classes_root: &str) -> bool {
    CLSIDS.iter().any(|c| registered(classes_root, c).is_some_and(|p| ours(&p) && !std::path::Path::new(&p).exists()))
}

/// Removes a registration of ours whose DLL no longer exists: on it every app's Open/Save dialog fails, and some apps crash
/// (issue 82). Windows' own dialog comes back. Returns `true` only when a dangling registration existed and is now gone.
pub fn drop_dangling(classes_root: &str) -> bool {
    drop_dangling_with(classes_root, disable)
}

fn drop_dangling_with(classes_root: &str, disable_fn: impl FnOnce(&str) -> anyhow::Result<()>) -> bool {
    if !any_dangling(classes_root) {
        return false;
    }
    disable_fn(classes_root).is_ok() && !any_dangling(classes_root)
}

pub fn is_enabled(classes_root: &str) -> bool {
    CLSIDS.iter().all(|c| registered(classes_root, c).is_some_and(|p| ours(&p) && std::path::Path::new(&p).exists()))
}

/// While our DLL is registered (even if its file is currently missing so a follow/update can repair it):
/// points our classes at `dll` if they differ, never touching absent or foreign classes.
///
/// Half-ours / half-foreign state: when one class belongs to another program and the other belongs to us,
/// removing our half leaves no mismatched Open/Save pair and never overwrites the other program's registration.
/// True when it changed something.
pub fn point_to(dll: &str, classes_root: &str) -> bool {
    point_to_with(dll, classes_root, |root, clsid| owner_of(root, clsid), write_clsid)
}

fn point_to_with(
    dll: &str,
    classes_root: &str,
    read_owner: impl Fn(&str, &str) -> Owner,
    write_fn: impl Fn(&str, &str, &str) -> anyhow::Result<()>,
) -> bool {
    // Mixed ownership: drop our half so the foreign program stays untouched and Open/Save is not left mismatched.
    if any_other(classes_root) {
        return any_ours(classes_root) && disable(classes_root).is_ok();
    }
    if !any_ours(classes_root) || !std::path::Path::new(dll).exists() {
        return false;
    }
    let mut changed = false;
    for c in CLSIDS {
        // Re-read immediately before each write: never write an absent class or overwrite a foreign one.
        match read_owner(classes_root, c) {
            Owner::Other(_) => {
                let _ = disable(classes_root);
                return changed;
            }
            Owner::Absent => continue,
            Owner::Ours(p) if p.eq_ignore_ascii_case(dll) => continue,
            Owner::Ours(_) => {
                if write_fn(classes_root, c, dll).is_ok() {
                    changed = true;
                }
            }
        }
    }
    changed
}

/// While enabled, a DLL that moved (reinstalled elsewhere, rebuilt) would leave every app's
/// file dialog broken: point our stale classes at `dll`, never touching absent or foreign classes.
/// True when it changed something.
pub fn heal(dll: &str, classes_root: &str) -> bool {
    if any_other(classes_root) || !std::path::Path::new(dll).exists() {
        return false;
    }
    let mut changed = false;
    for c in CLSIDS {
        if let Owner::Ours(p) = owner_of(classes_root, c)
            && !p.eq_ignore_ascii_case(dll)
            && !std::path::Path::new(&p).exists()
            && write_clsid(classes_root, c, dll).is_ok()
        {
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_disable_heal_in_scratch_key() {
        let root = format!(r"Software\rustyfiles-dlg-test-{}\Classes", std::process::id());
        let dir = std::env::temp_dir().join(format!("rf-dlg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dll = dir.join(DLL_NAME);
        std::fs::write(&dll, b"x").unwrap();
        let dll = dll.to_string_lossy().into_owned();
        assert!(!is_enabled(&root));
        assert!(!any_other(&root));
        enable(&dll, &root).unwrap();
        assert!(is_enabled(&root));
        assert!(!any_other(&root));
        assert_eq!(CURRENT_USER.open(server_key(&root, CLSIDS[1])).unwrap().get_string("ThreadingModel").unwrap(), "Apartment");
        // the DLL moved: heal points at the new one
        let moved = dir.join("yeni").join(DLL_NAME);
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&dll, &moved).unwrap();
        let moved = moved.to_string_lossy().into_owned();
        assert!(heal(&moved, &root));
        assert_eq!(registered(&root, CLSIDS[0]).as_deref(), Some(moved.as_str()));
        assert!(!heal(&moved, &root));
        // the DLL vanished (a virus scanner, a broken update): it no longer counts as enabled, and the registration goes rather than
        // breaking every app's dialog
        assert!(!drop_dangling(&root) && !any_dangling(&root));
        std::fs::remove_file(&moved).unwrap();
        assert!(!is_enabled(&root) && any_ours(&root) && any_dangling(&root));
        // point_to can still repair a missing-file registration of ours to a valid copy
        let repaired = dir.join("repaired").join(DLL_NAME);
        std::fs::create_dir_all(repaired.parent().unwrap()).unwrap();
        std::fs::write(&repaired, b"x").unwrap();
        let repaired_s = repaired.to_string_lossy().into_owned();
        assert!(point_to(&repaired_s, &root) && is_enabled(&root) && !any_dangling(&root));
        std::fs::remove_file(&repaired).unwrap();
        assert!(any_dangling(&root));
        assert!(drop_dangling(&root));
        assert!(!any_ours(&root) && !any_dangling(&root) && registered_paths(&root).is_empty());
        std::fs::write(&moved, b"x").unwrap();
        enable(&moved, &root).unwrap();
        disable(&root).unwrap();
        assert!(!is_enabled(&root));
        // someone else's server (including upstream rustyfiles_dialog.dll) stays untouched
        let k = CURRENT_USER.create(server_key(&root, CLSIDS[0])).unwrap();
        k.set_string("", r"C:\Other\rustyfiles_dialog.dll").unwrap();
        assert!(!any_ours(&root) && !is_enabled(&root));
        assert!(any_other(&root));
        disable(&root).unwrap();
        assert_eq!(registered(&root, CLSIDS[0]).as_deref(), Some(r"C:\Other\rustyfiles_dialog.dll"));
        let _ = CURRENT_USER.remove_tree(format!(r"Software\rustyfiles-dlg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disable_reports_errors_and_not_found_is_success() {
        let base = format!(r"Software\rustyfiles-dlg-diserr-{}", std::process::id());
        let root = format!(r"{base}\Classes");
        let dir = std::env::temp_dir().join(format!("rf-dlg-diserr-{}", std::process::id()));
        struct Guard(std::path::PathBuf, String);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = CURRENT_USER.remove_tree(&self.1);
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _guard = Guard(dir.clone(), base);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dll = dir.join(DLL_NAME);
        std::fs::write(&dll, b"x").unwrap();
        let dll_s = dll.to_string_lossy().into_owned();
        enable(&dll_s, &root).unwrap();

        // A failed remove_tree must return Err and leave drop_dangling honest (false).
        let err = disable_with(&root, |_| Err(anyhow::anyhow!("access denied"))).unwrap_err();
        assert!(err.to_string().contains("still active"), "{err:#}");
        std::fs::remove_file(&dll).unwrap();
        assert!(any_dangling(&root));
        assert!(!drop_dangling_with(&root, |_| Err(anyhow::anyhow!("access denied"))));
        assert!(any_dangling(&root));

        // Not-found when already deleted must succeed.
        assert!(CURRENT_USER.remove_tree(format!(r"{root}\CLSID\{}", CLSIDS[0])).is_ok());
        assert!(CURRENT_USER.remove_tree(format!(r"{root}\CLSID\{}", CLSIDS[1])).is_ok());
        disable(&root).unwrap();
        assert!(!any_ours(&root));
        assert!(is_not_found_code(ERROR_FILE_NOT_FOUND.to_hresult()));
        assert!(is_not_found_code(ERROR_PATH_NOT_FOUND.to_hresult()));
    }

    #[test]
    fn ownership_is_rechecked_and_half_foreign_drops_only_our_half() {
        let base = format!(r"Software\rustyfiles-dlg-own-{}", std::process::id());
        let root = format!(r"{base}\Classes");
        let dir = std::env::temp_dir().join(format!("rf-dlg-own-{}", std::process::id()));
        struct Guard(std::path::PathBuf, String);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = CURRENT_USER.remove_tree(&self.1);
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _guard = Guard(dir.clone(), base);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dll = dir.join(DLL_NAME);
        let dll2 = dir.join("v2").join(DLL_NAME);
        std::fs::create_dir_all(dll2.parent().unwrap()).unwrap();
        std::fs::write(&dll, b"v1").unwrap();
        std::fs::write(&dll2, b"v2").unwrap();
        let dll_s = dll.to_string_lossy().into_owned();
        let dll2_s = dll2.to_string_lossy().into_owned();

        // Half-ours / half-foreign: enable refuses without overwriting foreign; point_to drops our half only.
        let k0 = CURRENT_USER.create(server_key(&root, CLSIDS[0])).unwrap();
        k0.set_string("", &dll_s).unwrap();
        let k1 = CURRENT_USER.create(server_key(&root, CLSIDS[1])).unwrap();
        k1.set_string("", r"C:\Foreign\other_dialog.dll").unwrap();
        assert!(enable(&dll2_s, &root).is_err());
        assert_eq!(registered(&root, CLSIDS[1]).as_deref(), Some(r"C:\Foreign\other_dialog.dll"));
        assert!(point_to(&dll2_s, &root));
        assert_eq!(registered(&root, CLSIDS[0]), None, "our half removed so Open/Save is not mismatched");
        assert_eq!(registered(&root, CLSIDS[1]).as_deref(), Some(r"C:\Foreign\other_dialog.dll"), "foreign class untouched");

        // Race simulated during enable: CLSIDS[1] becomes foreign right before its write.
        let _ = CURRENT_USER.remove_tree(format!(r"{root}\CLSID\{}", CLSIDS[1]));
        let reads = std::cell::Cell::new(0usize);
        let res = enable_with(
            &dll2_s,
            &root,
            |r, c| {
                let n = reads.get();
                reads.set(n + 1);
                // First two reads are pre-check (both absent). Fourth read (immediately before writing CLSIDS[1]) sees foreign.
                if n == 3 && c == CLSIDS[1] {
                    let k = CURRENT_USER.create(server_key(r, c)).unwrap();
                    let _ = k.set_string("", r"C:\Foreign\race_dialog.dll");
                    return Owner::Other(r"C:\Foreign\race_dialog.dll".into());
                }
                owner_of(r, c)
            },
            write_clsid,
            remove_clsid,
        );
        assert!(res.is_err());
        assert_eq!(registered(&root, CLSIDS[0]), None, "rolled back our half after concurrent foreign claim");
        assert_eq!(registered(&root, CLSIDS[1]).as_deref(), Some(r"C:\Foreign\race_dialog.dll"), "concurrent foreign claim preserved");

        // point_to must not claim an absent class.
        let _ = CURRENT_USER.remove_tree(format!(r"{root}\CLSID\{}", CLSIDS[1]));
        let k0 = CURRENT_USER.create(server_key(&root, CLSIDS[0])).unwrap();
        k0.set_string("", &dll_s).unwrap();
        assert!(point_to(&dll2_s, &root));
        assert_eq!(registered(&root, CLSIDS[0]).as_deref(), Some(dll2_s.as_str()));
        assert_eq!(registered(&root, CLSIDS[1]), None, "follow must not claim an absent class");
    }

    #[test]
    fn failed_enable_rolls_back_only_this_calls_writes_and_restores_previous_ours() {
        let base = format!(r"Software\rustyfiles-dlg-rollback-{}", std::process::id());
        let root = format!(r"{base}\Classes");
        let dir = std::env::temp_dir().join(format!("rf-dlg-rollback-{}", std::process::id()));
        struct Guard(std::path::PathBuf, String);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = CURRENT_USER.remove_tree(&self.1);
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _guard = Guard(dir.clone(), base);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let v1 = dir.join("v1").join(DLL_NAME);
        let v2 = dir.join("v2").join(DLL_NAME);
        std::fs::create_dir_all(v1.parent().unwrap()).unwrap();
        std::fs::create_dir_all(v2.parent().unwrap()).unwrap();
        std::fs::write(&v1, b"v1").unwrap();
        std::fs::write(&v2, b"v2").unwrap();
        let v1_s = v1.to_string_lossy().into_owned();
        let v2_s = v2.to_string_lossy().into_owned();

        // Case 1: both absent, write fails on second CLSID -> first is removed so no half state remains.
        let err = enable_with(
            &v2_s,
            &root,
            owner_of,
            |r, c, d| if c == CLSIDS[1] { Err(anyhow::anyhow!("save failed")) } else { write_clsid(r, c, d) },
            remove_clsid,
        )
        .unwrap_err();
        assert!(err.to_string().contains("save failed"), "{err:#}");
        assert_eq!(registered(&root, CLSIDS[0]), None, "first CLSID must be rolled back");
        assert_eq!(registered(&root, CLSIDS[1]), None);
        assert!(!any_ours(&root));

        // Case 2: both already ours at v1, write fails on second CLSID -> first is restored to v1, not deleted.
        enable(&v1_s, &root).unwrap();
        let err = enable_with(
            &v2_s,
            &root,
            owner_of,
            |r, c, d| if c == CLSIDS[1] && d == v2_s { Err(anyhow::anyhow!("save failed")) } else { write_clsid(r, c, d) },
            remove_clsid,
        )
        .unwrap_err();
        assert!(err.to_string().contains("save failed"), "{err:#}");
        assert_eq!(registered(&root, CLSIDS[0]).as_deref(), Some(v1_s.as_str()), "previous working v1 must be restored");
        assert_eq!(registered(&root, CLSIDS[1]).as_deref(), Some(v1_s.as_str()));
        assert!(is_enabled(&root));

        // Case 3: partial half state [Ours(v1), Absent], write writes second then fails -> restored to [Ours(v1), Absent].
        remove_clsid(&root, CLSIDS[1]).unwrap();
        assert!(any_ours(&root) && !is_enabled(&root));
        let err = enable_with(
            &v2_s,
            &root,
            owner_of,
            |r, c, d| {
                write_clsid(r, c, d)?;
                if c == CLSIDS[1] && d == v2_s {
                    anyhow::bail!("partial write failure");
                }
                Ok(())
            },
            remove_clsid,
        )
        .unwrap_err();
        assert!(err.to_string().contains("partial write failure"), "{err:#}");
        assert_eq!(registered(&root, CLSIDS[0]).as_deref(), Some(v1_s.as_str()));
        assert_eq!(registered(&root, CLSIDS[1]), None, "newly added second CLSID must be removed on rollback");

        // Turning on again from that half state repairs both CLSIDs to v2.
        enable(&v2_s, &root).unwrap();
        assert!(is_enabled(&root));
        assert_eq!(registered(&root, CLSIDS[0]).as_deref(), Some(v2_s.as_str()));
        assert_eq!(registered(&root, CLSIDS[1]).as_deref(), Some(v2_s.as_str()));

        // Case 4: verification fails after both written -> restored to v1, foreign race winner untouched.
        enable(&v1_s, &root).unwrap();
        let reads = std::cell::Cell::new(0usize);
        let err = enable_with(
            &v2_s,
            &root,
            |r, c| {
                let n = reads.get();
                reads.set(n + 1);
                // 0,1 pre-check; 2,3 pre-write; 4 verification of CLSIDS[0] simulates mismatch.
                if n == 4 && c == CLSIDS[0] {
                    let k = CURRENT_USER.create(server_key(r, CLSIDS[1])).unwrap();
                    let _ = k.set_string("", r"C:\Foreign\winner.dll");
                    return Owner::Other(r"C:\Foreign\winner.dll".into());
                }
                owner_of(r, c)
            },
            write_clsid,
            remove_clsid,
        )
        .unwrap_err();
        assert!(err.to_string().contains("verification failed"), "{err:#}");
        assert_eq!(registered(&root, CLSIDS[0]).as_deref(), Some(v1_s.as_str()), "CLSIDS[0] restored to v1");
        assert_eq!(registered(&root, CLSIDS[1]).as_deref(), Some(r"C:\Foreign\winner.dll"), "foreign winner untouched");
    }

    #[test]
    fn our_registrations_returns_only_our_keys_and_paths() {
        let base = format!(r"Software\rustyfiles-dlg-ours-{}", std::process::id());
        let root = format!(r"{base}\Classes");
        let dir = std::env::temp_dir().join(format!("rf-dlg-ours-{}", std::process::id()));
        struct Guard(std::path::PathBuf, String);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = CURRENT_USER.remove_tree(&self.1);
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _guard = Guard(dir.clone(), base);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dll = dir.join(DLL_NAME);
        std::fs::write(&dll, b"x").unwrap();
        let dll_s = dll.to_string_lossy().into_owned();

        assert!(our_registrations(&root).is_empty());
        let k0 = CURRENT_USER.create(server_key(&root, CLSIDS[0])).unwrap();
        k0.set_string("", &dll_s).unwrap();
        let k1 = CURRENT_USER.create(server_key(&root, CLSIDS[1])).unwrap();
        k1.set_string("", r"C:\Foreign\other.dll").unwrap();
        assert_eq!(our_registrations(&root), vec![(CLSIDS[0], dll_s.clone())]);

        let k1 = CURRENT_USER.create(server_key(&root, CLSIDS[1])).unwrap();
        k1.set_string("", &dll_s).unwrap();
        assert_eq!(our_registrations(&root), vec![(CLSIDS[0], dll_s.clone()), (CLSIDS[1], dll_s)]);
    }
}
