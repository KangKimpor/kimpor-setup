//! Embeds our original app icon and Win32 manifest (PerMonitorV2, longPathAware, ComCtl v6)
//! directly into a `.res` file so builds never depend on external `rc.exe`.

use std::{env, fs, path::Path};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/app.manifest");

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }

    fn entry(res: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
        res.extend((data.len() as u32).to_le_bytes());
        res.extend(32u32.to_le_bytes());
        for v in [0xffffu16, kind, 0xffff, id, 0, 0, 0x1030, 0x0409, 0, 0, 0, 0] {
            res.extend(v.to_le_bytes());
        }
        res.extend(data);
        res.resize(res.len().next_multiple_of(4), 0);
    }

    let ico = fs::read("assets/icon.ico").expect("missing explorer/assets/icon.ico");
    let manifest = fs::read("assets/app.manifest").expect("missing explorer/assets/app.manifest");

    let mut res = Vec::new();
    // Standard 32-byte empty header record required at the start of a .res file.
    entry(&mut res, 0, 0, &[]);

    let count = u16::from_le_bytes([ico[4], ico[5]]);
    let mut group = ico[..6].to_vec();
    for i in 0..count {
        let dir = &ico[6 + i as usize * 16..][..16];
        let size = u32::from_le_bytes(dir[8..12].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(dir[12..16].try_into().unwrap()) as usize;
        entry(&mut res, 3, i + 1, &ico[offset..offset + size]);
        group.extend(&dir[..12]);
        group.extend((i + 1).to_le_bytes());
    }
    entry(&mut res, 14, 1, &group);
    entry(&mut res, 24, 1, &manifest);

    let out = env::var("OUT_DIR").unwrap();
    let res_path = Path::new(&out).join("explorer.res");
    fs::write(&res_path, res).expect("failed to write explorer.res");
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
    println!("cargo:rustc-link-arg-bins=/MANIFEST:NO");
}
