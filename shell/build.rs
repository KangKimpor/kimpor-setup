//! Embeds the per-monitor DPI v2 + longPathAware manifest in a minimal Win32 .res file
//! without requiring external rc.exe tools.

use std::{env, fs, path::Path};

fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }

    let manifest = fs::read("app.manifest").expect("missing shell/app.manifest");
    let mut res = Vec::new();
    push_entry(&mut res, 0, 0, &[]);
    // RT_MANIFEST = 24, CREATEPROCESS_MANIFEST_RESOURCE_ID = 1
    push_entry(&mut res, 24, 1, &manifest);

    let out = env::var("OUT_DIR").expect("OUT_DIR missing");
    let file = Path::new(&out).join("manifest.res");
    fs::write(&file, res).expect("failed to write manifest.res");

    println!("cargo:rustc-link-arg-bins={}", file.display());
    println!("cargo:rustc-link-arg-bins=/MANIFEST:NO");
}

fn push_entry(res: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    res.extend((data.len() as u32).to_le_bytes());
    res.extend(32u32.to_le_bytes());
    for v in [0xffff, kind, 0xffff, id, 0, 0, 0x1030, 0x0409, 0, 0, 0, 0] {
        res.extend(v.to_le_bytes());
    }
    res.extend(data);
    res.resize(res.len().next_multiple_of(4), 0);
}
