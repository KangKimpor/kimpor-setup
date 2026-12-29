//! Safe tests for `shell/install.ps1`.
//!
//! NEVER runs `-ReplaceShell` or `-Restore` against real files or the real registry;
//! only tests PowerShell syntax validity, mutually exclusive flags, and `-ReplaceShell`
//! refusal when any required binary is missing in an isolated temporary directory.

use std::path::PathBuf;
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

#[test]
fn install_script_has_valid_powershell_syntax() {
    let script = install_script();
    assert!(script.is_file(), "shell/install.ps1 must exist");
    let ps_cmd = format!(
        "$errs = $null; [void][System.Management.Automation.Language.Parser]::ParseFile('{}', [ref]$null, [ref]$errs); if ($errs.Count -gt 0) {{ $errs | ForEach-Object {{ Write-Error $_.Message }}; exit 1 }}",
        script.display().to_string().replace('\'', "''")
    );
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps_cmd])
        .output()
        .expect("failed to invoke powershell");
    assert!(
        out.status.success(),
        "PowerShell parse error: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn install_script_refuses_replace_shell_when_any_program_is_missing() {
    let src = temp_dir("missing-src");
    let dst = temp_dir("missing-dst");

    // Put 3 of the 4 required binaries in the temp source folder, omitting kimpor-explorer.exe.
    for present in ["kimpor-guard.exe", "kimpor-shell.exe", "kimpors-dock.exe"] {
        std::fs::write(src.join(present), b"stub").unwrap();
    }

    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(install_script())
        .arg("-ReplaceShell")
        .arg("-SourceDir")
        .arg(&src)
        .arg("-InstallDir")
        .arg(&dst)
        .output()
        .expect("failed to run install.ps1");

    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        !out.status.success(),
        "install.ps1 MUST fail when kimpor-explorer.exe is missing (stdout={stdout}, stderr={stderr})"
    );
    assert!(
        stderr.contains("kimpor-explorer.exe") || stdout.contains("kimpor-explorer.exe"),
        "error output should name the missing program (stdout={stdout}, stderr={stderr})"
    );
    // Nothing should have been copied into dst either!
    assert!(
        std::fs::read_dir(&dst).unwrap().next().is_none(),
        "install.ps1 must not copy anything when pre-flight check fails"
    );

    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&dst);
}

#[test]
fn install_script_refuses_replace_shell_and_restore_together() {
    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(install_script())
        .arg("-ReplaceShell")
        .arg("-Restore")
        .output()
        .expect("failed to run install.ps1");

    assert!(
        !out.status.success(),
        "install.ps1 must reject mutually exclusive -ReplaceShell and -Restore"
    );
}
