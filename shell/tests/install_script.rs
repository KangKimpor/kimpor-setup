//! Safe tests for `shell/install.ps1`.
//!
//! NEVER touches real Winlogon, real HKCU\Software\Classes, or real Start Menu folders.
//! Registry round-trip tests run strictly against a throwaway key under
//! `HKCU\Software\KimporTest\install-test-<pid>` and delete that key in a RAII drop guard.

use std::path::{Path, PathBuf};
use std::process::Command;

fn install_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("install.ps1")
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kimpor-install-test-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Builds a minimal valid 64-bit Windows PE header (MZ + PE\0\0 + AMD64 + PE32+ magic, 512 bytes).
fn minimal_valid_pe_bytes() -> Vec<u8> {
    let mut buf = vec![0u8; 512];
    buf[0] = b'M';
    buf[1] = b'Z';
    let pe_off: u32 = 0x80;
    buf[0x3C..0x40].copy_from_slice(&pe_off.to_le_bytes());
    let o = pe_off as usize;
    buf[o..o + 4].copy_from_slice(b"PE\0\0");
    buf[o + 4..o + 6].copy_from_slice(&0x8664u16.to_le_bytes()); // IMAGE_FILE_MACHINE_AMD64
    buf[o + 24..o + 26].copy_from_slice(&0x020Bu16.to_le_bytes()); // PE32+ magic
    buf
}

fn write_four_valid_exes(dir: &Path) {
    let pe = minimal_valid_pe_bytes();
    for bin in [
        "kimpor-guard.exe",
        "kimpor-shell.exe",
        "kimpor-explorer.exe",
        "kimpors-dock.exe",
    ] {
        std::fs::write(dir.join(bin), &pe).unwrap();
    }
}

struct ThrowawayRegGuard {
    root_subkey: String,
}

impl ThrowawayRegGuard {
    fn new(label: &str) -> Self {
        let root_subkey = format!(r"Software\KimporTest\{label}-{}", std::process::id());
        let g = Self { root_subkey };
        g.cleanup();
        g
    }

    fn cleanup(&self) {
        let _ = Command::new("reg")
            .args(["delete", &format!(r"HKCU\{}", self.root_subkey), "/f"])
            .output();
        // Also remove the parent HKCU\Software\KimporTest if it is now completely empty.
        let ps = r"$k = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Software\KimporTest', $false); if ($null -ne $k) { $empty = ($k.SubKeyCount -eq 0 -and $k.ValueCount -eq 0); $k.Dispose(); if ($empty) { [Microsoft.Win32.Registry]::CurrentUser.DeleteSubKey('Software\KimporTest', $false) } }";
        let _ = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", ps])
            .output();
    }
}

impl Drop for ThrowawayRegGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

fn run_ps(args: &[&str]) -> std::process::Output {
    Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
        ])
        .args(args)
        .output()
        .expect("failed to invoke powershell")
}

#[test]
fn install_script_has_valid_powershell_syntax() {
    let script = install_script();
    assert!(script.is_file(), "shell/install.ps1 must exist");
    let ps_cmd = format!(
        "$errs = $null; [void][System.Management.Automation.Language.Parser]::ParseFile('{}', [ref]$null, [ref]$errs); if ($errs.Count -gt 0) {{ $errs | ForEach-Object {{ Write-Error $_.Message }}; exit 1 }}",
        script.display().to_string().replace('\'', "''")
    );
    let out = run_ps(&["-Command", &ps_cmd]);
    assert!(
        out.status.success(),
        "PowerShell parse error: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn install_script_refuses_missing_and_empty_or_non_pe_binaries() {
    let src = temp_dir("invalid-src");
    let dst = temp_dir("invalid-dst");
    let cfg = temp_dir("invalid-cfg");
    let sm = temp_dir("invalid-sm");
    let reg = ThrowawayRegGuard::new("invalid");

    // 1. Missing binary -> refused.
    let pe = minimal_valid_pe_bytes();
    for present in ["kimpor-guard.exe", "kimpor-shell.exe", "kimpors-dock.exe"] {
        std::fs::write(src.join(present), &pe).unwrap();
    }
    let out = run_ps(&[
        "-File",
        &install_script().to_string_lossy(),
        "-ReplaceShell",
        "-SourceDir",
        &src.to_string_lossy(),
        "-InstallDir",
        &dst.to_string_lossy(),
        "-ConfigDir",
        &cfg.to_string_lossy(),
        "-StartMenuDir",
        &sm.to_string_lossy(),
        "-RegistryRoot",
        &reg.root_subkey,
    ]);
    assert!(!out.status.success(), "must refuse missing kimpor-explorer.exe");

    // 2. Empty / stub non-PE file -> ALSO refused!
    std::fs::write(src.join("kimpor-explorer.exe"), b"").unwrap();
    let out2 = run_ps(&[
        "-File",
        &install_script().to_string_lossy(),
        "-ReplaceShell",
        "-SourceDir",
        &src.to_string_lossy(),
        "-InstallDir",
        &dst.to_string_lossy(),
        "-ConfigDir",
        &cfg.to_string_lossy(),
        "-StartMenuDir",
        &sm.to_string_lossy(),
        "-RegistryRoot",
        &reg.root_subkey,
    ]);
    assert!(
        !out2.status.success(),
        "must refuse empty/non-PE binary (stdout={}, stderr={})",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(
        std::fs::read_dir(&dst).unwrap().next().is_none(),
        "must not stage anything when pre-flight validation fails"
    );

    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&dst);
    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&sm);
}

#[test]
fn install_preserves_existing_winlogon_values_versions_installs_and_restores_safely() {
    let src = temp_dir("roundtrip-src");
    let dst = temp_dir("roundtrip-dst");
    let cfg = temp_dir("roundtrip-cfg");
    let sm = temp_dir("roundtrip-sm");
    let reg = ThrowawayRegGuard::new("roundtrip");
    write_four_valid_exes(&src);

    // Pre-populate sibling Winlogon value (ExcludeProfileDirs) AND an existing Folder DelegateExecute
    // AND a user shortcut inside StartMenuDir that must NOT be deleted on -Restore!
    let winlogon = format!(
        r"HKCU\{}\Software\Microsoft\Windows NT\CurrentVersion\Winlogon",
        reg.root_subkey
    );
    let folder_cmd = format!(
        r"HKCU\{}\Software\Classes\Folder\shell\open\command",
        reg.root_subkey
    );
    assert!(Command::new("reg")
        .args(["add", &winlogon, "/v", "ExcludeProfileDirs", "/t", "REG_SZ", "/d", "AppData\\Local", "/f"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(Command::new("reg")
        .args(["add", &folder_cmd, "/ve", "/t", "REG_EXPAND_SZ", "/d", "%SystemRoot%\\Explorer.exe", "/f"])
        .output()
        .unwrap()
        .status
        .success());
    let user_shortcut = sm.join("UserOwnShortcut.txt");
    std::fs::write(&user_shortcut, b"keep me").unwrap();

    // Run -ReplaceShell against throwaway registry root.
    let out = run_ps(&[
        "-File",
        &install_script().to_string_lossy(),
        "-ReplaceShell",
        "-SourceDir",
        &src.to_string_lossy(),
        "-InstallDir",
        &dst.to_string_lossy(),
        "-ConfigDir",
        &cfg.to_string_lossy(),
        "-StartMenuDir",
        &sm.to_string_lossy(),
        "-RegistryRoot",
        &reg.root_subkey,
    ]);
    assert!(
        out.status.success(),
        "install -ReplaceShell failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Verify ExcludeProfileDirs survived untouched!
    let q_excl = Command::new("reg")
        .args(["query", &winlogon, "/v", "ExcludeProfileDirs"])
        .output()
        .unwrap();
    assert!(q_excl.status.success(), "ExcludeProfileDirs MUST survive install!");
    assert!(String::from_utf8_lossy(&q_excl.stdout).contains("AppData\\Local"));

    // Verify RECOVERY.txt was written beside install and contains Ctrl+Shift+Esc instructions.
    let recovery = std::fs::read_to_string(dst.join("RECOVERY.txt")).unwrap();
    assert!(recovery.contains("Ctrl+Shift+Esc"));
    assert!(recovery.contains("Winlogon"));

    // Verify DelegateExecute override + Directory/Drive default verb 'open' were written.
    let q_del = Command::new("reg")
        .args(["query", &folder_cmd, "/v", "DelegateExecute"])
        .output()
        .unwrap();
    assert!(q_del.status.success(), "DelegateExecute override must be written");

    let dir_shell = format!(r"HKCU\{}\Software\Classes\Directory\shell", reg.root_subkey);
    let q_dir = Command::new("reg")
        .args(["query", &dir_shell, "/ve"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&q_dir.stdout).contains("open"));

    // Upgrade install creates a SECOND versioned folder and keeps the first!
    let out_upg = run_ps(&[
        "-File",
        &install_script().to_string_lossy(),
        "-ReplaceShell",
        "-SourceDir",
        &src.to_string_lossy(),
        "-InstallDir",
        &dst.to_string_lossy(),
        "-ConfigDir",
        &cfg.to_string_lossy(),
        "-StartMenuDir",
        &sm.to_string_lossy(),
        "-RegistryRoot",
        &reg.root_subkey,
    ]);
    assert!(out_upg.status.success());
    let versions: Vec<_> = std::fs::read_dir(dst.join("versions"))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(versions.len(), 2, "must keep previous version alongside new version");

    // Simulate user switching Winlogon\Shell to a third-party shell BEFORE running -Restore:
    // -Restore must NOT clobber a Shell value it no longer owns, while STILL restoring folder handlers!
    assert!(Command::new("reg")
        .args(["add", &winlogon, "/v", "Shell", "/t", "REG_SZ", "/d", "C:\\OtherShell\\other.exe", "/f"])
        .output()
        .unwrap()
        .status
        .success());

    let out_rest = run_ps(&[
        "-File",
        &install_script().to_string_lossy(),
        "-Restore",
        "-InstallDir",
        &dst.to_string_lossy(),
        "-ConfigDir",
        &cfg.to_string_lossy(),
        "-StartMenuDir",
        &sm.to_string_lossy(),
        "-RegistryRoot",
        &reg.root_subkey,
    ]);
    assert!(
        out_rest.status.success(),
        "install -Restore failed: {}\n{}",
        String::from_utf8_lossy(&out_rest.stdout),
        String::from_utf8_lossy(&out_rest.stderr)
    );

    // Third-party Shell value must still be intact!
    let q_shell = Command::new("reg")
        .args(["query", &winlogon, "/v", "Shell"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&q_shell.stdout).contains("other.exe"));

    // Original REG_EXPAND_SZ Folder\shell\open\command must be restored with its original type!
    let q_folder = Command::new("reg")
        .args(["query", &folder_cmd, "/ve"])
        .output()
        .unwrap();
    let f_out = String::from_utf8_lossy(&q_folder.stdout);
    assert!(f_out.contains("REG_EXPAND_SZ"), "original REG_EXPAND_SZ type must be restored: {f_out}");
    assert!(f_out.contains("%SystemRoot%\\Explorer.exe"), "original unexpanded value must be restored: {f_out}");

    // User's own file in StartMenuDir must NOT have been deleted, while Kimpor's shortcuts were removed!
    assert!(user_shortcut.is_file(), "must not wipe unrelated files in StartMenuDir");
    assert!(!sm.join("Kimpor Explorer.lnk").exists());

    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&dst);
    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&sm);
}

#[test]
fn install_script_refuses_replace_shell_and_restore_together() {
    let dst = temp_dir("both-dst");
    let cfg = temp_dir("both-cfg");
    let sm = temp_dir("both-sm");
    let reg = ThrowawayRegGuard::new("both");
    let out = run_ps(&[
        "-File",
        &install_script().to_string_lossy(),
        "-ReplaceShell",
        "-Restore",
        "-InstallDir",
        &dst.to_string_lossy(),
        "-ConfigDir",
        &cfg.to_string_lossy(),
        "-StartMenuDir",
        &sm.to_string_lossy(),
        "-RegistryRoot",
        &reg.root_subkey,
    ]);
    assert!(!out.status.success());
    let _ = std::fs::remove_dir_all(&dst);
    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&sm);
}
