#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // The shell guard's question before it is given the place of Explorer: does this program start here at all, and is it one that can
    // be the shell (an older one would take the word for a folder)?
    if std::env::args().nth(1).as_deref() == Some("--shell-check") {
        return;
    }
    // Always run in Kimpor's Files isolated profile mode, ignoring any inherited
    // RUSTYFILES_CONFIG_DIR that may belong to an upstream rustyfiles installation.
    // The guard passes `--state-dir <dir>` on real starts (M10); tests override via KIMPORS_FILES_CONFIG_DIR.
    #[cfg(windows)]
    {
        let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
        let arg_dir = args
            .windows(2)
            .find(|w| w[0] == "--state-dir")
            .map(|w| std::path::PathBuf::from(&w[1]))
            .filter(|p| !p.as_os_str().is_empty());
        let dir = arg_dir
            .or_else(|| std::env::var_os("KIMPORS_FILES_CONFIG_DIR").filter(|s| !s.is_empty()).map(std::path::PathBuf::from))
            .or_else(|| dirs::data_local_dir().map(|base| base.join("KimporsDock").join("Files")));
        let Some(dir) = dir else { return };
        // Before starting any other threads.
        unsafe { std::env::set_var("RUSTYFILES_CONFIG_DIR", dir) };
    }
    rf_app::main();
    rf_app::end_after_pdf(0);
}
