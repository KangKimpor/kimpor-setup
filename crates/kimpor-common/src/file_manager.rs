//! The switch between Kimpor's Explorer and Windows File Explorer. It is the per-user folder
//! handlers themselves, so the dock, the shell, the guard and the installer cannot disagree.
//!
//! On, folders, drives and folder windows like This PC start `kimpors-dock.exe --explorer`, and so
//! does the "open new window" verb. Win+E does not follow that verb on every build of Windows, so
//! the running dock catches the key itself.
//! Off, those values are gone (or what they replaced is back) and Windows opens its own.

use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};

/// What a command line of ours contains. The guard and the installer match the same text.
const OWNED: &str = "kimpors-dock.exe\" --explorer";

/// Holds what was there before, one value per replaced value, named `key|value`.
const BACKUP: &str = r"Software\KimporsDock\FileManagerBackup";

struct Handler {
    /// The key whose default value is the command line.
    command: &'static str,
    /// The `shell` key above it, whose default names the verb to run.
    verb: Option<&'static str>,
    takes_folder: bool,
}

const HANDLERS: [Handler; 4] = [
    // First: the one that says whether the switch is on.
    Handler { command: r"Software\Classes\Directory\shell\open\command", verb: Some(r"Software\Classes\Directory\shell"), takes_folder: true },
    Handler { command: r"Software\Classes\Drive\shell\open\command", verb: Some(r"Software\Classes\Drive\shell"), takes_folder: true },
    Handler { command: r"Software\Classes\Folder\shell\open\command", verb: None, takes_folder: true },
    // Win+E.
    Handler { command: r"Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command", verb: None, takes_folder: false },
];

/// Whether folders open in Kimpor's Explorer.
pub fn is_on() -> bool {
    Registry::user().is_on()
}

/// Whether any handler still starts Kimpor's Explorer.
pub fn any_owned() -> bool {
    let registry = Registry::user();
    HANDLERS.iter().any(|h| registry.owns(h))
}

/// Makes `program` (a `kimpors-dock.exe`) the file manager.
pub fn switch_on(program: &Path) -> Result<()> {
    Registry::user().switch_on(program)?;
    announce();
    Ok(())
}

/// Gives folders back to Windows. Handlers that are not ours are left alone.
pub fn switch_off() -> Result<()> {
    Registry::user().switch_off()?;
    announce();
    Ok(())
}

/// If the switch is on but the program it names is gone (the folder was moved), names `program`
/// instead, so folders keep opening.
pub fn repair(program: &Path) {
    let registry = Registry::user();
    if registry.is_on() && registry.names_a_missing_program() {
        let _ = switch_on(program);
    }
}

fn announce() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

/// `HKCU`, or a key below it in tests.
struct Registry {
    root: String,
}

type Value = (REG_VALUE_TYPE, Vec<u8>);

fn text(value: &str) -> Value {
    (REG_SZ, value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect())
}

fn as_text(value: &Value) -> Option<String> {
    if value.0 != REG_SZ && value.0 != REG_EXPAND_SZ {
        return None;
    }
    let units: Vec<u16> = value.1.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
    Some(String::from_utf16_lossy(&units).trim_end_matches('\0').to_string())
}

fn check(status: WIN32_ERROR) -> Result<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(Error::from_raw_os_error(status.0 as i32))
    }
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

impl Registry {
    fn user() -> Self {
        Registry { root: String::new() }
    }

    fn path(&self, key: &str) -> HSTRING {
        if self.root.is_empty() {
            key.into()
        } else {
            format!("{}\\{key}", self.root).into()
        }
    }

    fn open(&self, key: &str, access: REG_SAM_FLAGS) -> Result<Option<Key>> {
        let mut handle = HKEY::default();
        let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &self.path(key), None, access, &mut handle) };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        check(status).map(|()| Some(Key(handle)))
    }

    fn read(&self, key: &str, name: &str) -> Result<Option<Value>> {
        let Some(key) = self.open(key, KEY_QUERY_VALUE)? else { return Ok(None) };
        let name = HSTRING::from(name);
        let mut kind = REG_VALUE_TYPE::default();
        let mut size = 0u32;
        let status = unsafe { RegQueryValueExW(key.0, &name, None, Some(&mut kind), None, Some(&mut size)) };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        check(status)?;
        let mut data = vec![0u8; size as usize];
        check(unsafe { RegQueryValueExW(key.0, &name, None, Some(&mut kind), Some(data.as_mut_ptr()), Some(&mut size)) })?;
        data.truncate(size as usize);
        Ok(Some((kind, data)))
    }

    fn write(&self, key: &str, name: &str, value: &Value) -> Result<()> {
        let mut handle = HKEY::default();
        check(unsafe {
            RegCreateKeyExW(HKEY_CURRENT_USER, &self.path(key), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut handle, None)
        })?;
        let handle = Key(handle);
        check(unsafe { RegSetValueExW(handle.0, &HSTRING::from(name), None, value.0, Some(&value.1)) })
    }

    fn delete(&self, key: &str, name: &str) -> Result<()> {
        let Some(key) = self.open(key, KEY_SET_VALUE)? else { return Ok(()) };
        let status = unsafe { RegDeleteValueW(key.0, &HSTRING::from(name)) };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        check(status)
    }

    fn command_line(&self, handler: &Handler) -> Option<String> {
        self.read(handler.command, "").ok().flatten().as_ref().and_then(as_text)
    }

    fn owns(&self, handler: &Handler) -> bool {
        self.command_line(handler).is_some_and(|c| c.to_ascii_lowercase().contains(OWNED))
    }

    fn is_on(&self) -> bool {
        self.owns(&HANDLERS[0])
    }

    fn program(&self, handler: &Handler) -> Option<PathBuf> {
        let command = self.command_line(handler)?;
        command.strip_prefix('"')?.split_once('"').map(|(program, _)| program.into())
    }

    /// The values a handler consists of: key, value name and what we write there.
    fn values(handler: &Handler, program: &str) -> Vec<(&'static str, &'static str, String)> {
        let folder = if handler.takes_folder { " \"%1\"" } else { "" };
        let mut values = vec![
            (handler.command, "", format!("\"{program}\" {}{folder}", crate::EXPLORER_ARG)),
            // Empty, so that the command line is used and not Windows' own COM handler.
            (handler.command, "DelegateExecute", String::new()),
        ];
        if let Some(verb) = handler.verb {
            values.push((verb, "", "open".into()));
        }
        values
    }

    fn switch_on(&self, program: &Path) -> Result<()> {
        if !crate::is_explorer(&program.to_string_lossy()) {
            return Err(Error::new(ErrorKind::InvalidInput, format!("{} is not {}", program.display(), crate::DOCK_EXE)));
        }
        let program = program.to_string_lossy().into_owned();
        let result = (|| {
            for handler in &HANDLERS {
                // Ours already: what it replaced is backed up and must stay.
                let ours = self.owns(handler);
                for (key, name, value) in Self::values(handler, &program) {
                    if !ours {
                        let saved = format!("{key}|{name}");
                        match self.read(key, name)? {
                            Some(old) => self.write(BACKUP, &saved, &old)?,
                            None => self.delete(BACKUP, &saved)?,
                        }
                    }
                    self.write(key, name, &text(&value))?;
                }
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = self.switch_off();
        }
        result
    }

    fn switch_off(&self) -> Result<()> {
        let mut failed = Ok(());
        for handler in HANDLERS.iter().filter(|h| self.owns(h)) {
            // The command goes last: if anything fails it is still ours and can be tried again.
            let restored = Self::values(handler, "").into_iter().rev().try_for_each(|(key, name, written)| {
                let is_command = key == handler.command && name.is_empty();
                // A value changed since we wrote it is somebody else's now.
                if !is_command && self.read(key, name)?.as_ref().and_then(as_text).as_deref() != Some(written.as_str()) {
                    return Ok(());
                }
                let saved = format!("{key}|{name}");
                match self.read(BACKUP, &saved)? {
                    Some(old) => self.write(key, name, &old)?,
                    None => self.delete(key, name)?,
                }
                self.delete(BACKUP, &saved)
            });
            failed = failed.and(restored);
        }
        failed
    }

    /// Whether a handler of ours names a program that is no longer there.
    fn names_a_missing_program(&self) -> bool {
        HANDLERS.iter().filter(|h| self.owns(h)).any(|h| self.program(h).is_some_and(|p| !p.is_file()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A registry below `HKCU\Software\KimporTest`, removed again afterwards.
    struct Scratch(Registry);

    impl Scratch {
        fn new(name: &str) -> Self {
            let scratch = Scratch(Registry { root: format!(r"Software\KimporTest\fm-{name}-{}", std::process::id()) });
            scratch.clear();
            scratch
        }
        fn clear(&self) {
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(self.0.root.as_str()));
                let _ = RegDeleteKeyW(HKEY_CURRENT_USER, &HSTRING::from(self.0.root.as_str()));
            }
        }
        fn read(&self, key: &str, name: &str) -> Option<String> {
            self.0.read(key, name).unwrap().as_ref().and_then(as_text)
        }
        fn everything(&self) -> Vec<Option<String>> {
            HANDLERS.iter().flat_map(|h| Registry::values(h, "")).map(|(k, n, _)| self.read(k, n)).collect()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            self.clear();
        }
    }

    const PROGRAM: &str = r"C:\Apps\Kimpor\kimpors-dock.exe";

    #[test]
    fn switching_on_and_off_leaves_nothing_behind() {
        let s = Scratch::new("clean");
        assert!(!s.0.is_on());
        s.0.switch_on(Path::new(PROGRAM)).unwrap();
        assert!(s.0.is_on());
        assert_eq!(s.0.program(&HANDLERS[0]).as_deref(), Some(Path::new(PROGRAM)));
        assert!(s.0.names_a_missing_program());
        assert_eq!(s.read(HANDLERS[0].command, "").unwrap(), format!("\"{PROGRAM}\" --explorer \"%1\""));
        assert_eq!(s.read(HANDLERS[3].command, "").unwrap(), format!("\"{PROGRAM}\" --explorer"));
        assert_eq!(s.read(HANDLERS[3].command, "DelegateExecute").as_deref(), Some(""));
        s.0.switch_off().unwrap();
        assert!(!s.0.is_on());
        assert!(s.everything().iter().all(Option::is_none), "{:?}", s.everything());
    }

    #[test]
    fn switching_off_brings_back_what_was_there() {
        let s = Scratch::new("restore");
        let folder = &HANDLERS[0];
        s.0.write(folder.command, "", &text("\"C:\\Other\\other.exe\" \"%1\"")).unwrap();
        s.0.write(folder.verb.unwrap(), "", &text("other")).unwrap();
        let before = s.everything();
        s.0.switch_on(Path::new(PROGRAM)).unwrap();
        // Twice, as after moving the program: the backup must still be the original.
        s.0.switch_on(Path::new(r"D:\New\kimpors-dock.exe")).unwrap();
        s.0.switch_off().unwrap();
        assert_eq!(s.everything(), before);
    }

    #[test]
    fn switching_off_leaves_another_file_manager_alone() {
        let s = Scratch::new("other");
        s.0.switch_on(Path::new(PROGRAM)).unwrap();
        s.0.write(HANDLERS[0].command, "", &text("\"C:\\Other\\other.exe\" \"%1\"")).unwrap();
        s.0.switch_off().unwrap();
        assert_eq!(s.read(HANDLERS[0].command, "").as_deref(), Some("\"C:\\Other\\other.exe\" \"%1\""));
        assert_eq!(s.read(HANDLERS[1].command, ""), None);
    }

    #[test]
    fn only_the_dock_program_can_be_the_file_manager() {
        let s = Scratch::new("name");
        assert!(s.0.switch_on(Path::new(r"C:\Apps\other.exe")).is_err());
        assert!(s.everything().iter().all(Option::is_none));
    }
}
