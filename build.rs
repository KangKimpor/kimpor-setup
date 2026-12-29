//! Compiles the HLSL to bytecode with the d3dcompiler that ships in Windows, so the
//! executable never has to load a shader compiler (saves ~5 MB of RAM and startup time).
use std::{env, ffi::c_void, ffi::CString, fs, path::Path, ptr::null_mut};

extern "system" {
    fn LoadLibraryA(name: *const i8) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const i8) -> *const c_void;
}

type D3DCompile = unsafe extern "system" fn(
    src: *const c_void, len: usize, name: *const i8, defines: *const c_void,
    include: *const c_void, entry: *const i8, target: *const i8, f1: u32, f2: u32,
    code: *mut *mut Blob, errors: *mut *mut Blob,
) -> i32;

#[repr(C)]
struct Blob { vtbl: *const [*const c_void; 5] }

unsafe fn bytes(b: *mut Blob) -> Vec<u8> {
    let v = &*(*b).vtbl;
    let ptr: extern "system" fn(*mut Blob) -> *const u8 = std::mem::transmute(v[3]);
    let len: extern "system" fn(*mut Blob) -> usize = std::mem::transmute(v[4]);
    std::slice::from_raw_parts(ptr(b), len(b)).to_vec()
}

fn main() {
    println!("cargo:rerun-if-changed=shaders/glass.hlsl");
    println!("cargo:rerun-if-changed=build.rs");
    let src = fs::read("shaders/glass.hlsl").unwrap();
    let out = env::var("OUT_DIR").unwrap();
    icon(&out);
    let compile: D3DCompile = unsafe {
        let f = GetProcAddress(LoadLibraryA(c"d3dcompiler_47.dll".as_ptr().cast()), c"D3DCompile".as_ptr().cast());
        assert!(!f.is_null(), "d3dcompiler_47.dll is missing");
        std::mem::transmute(f)
    };
    for entry in ["vs_full", "ps_down", "ps_blur", "vs_glass", "ps_glass", "vs_quad", "ps_quad"] {
        let target = if entry.starts_with("vs") { "vs_5_0" } else { "ps_5_0" };
        let (e, t) = (CString::new(entry).unwrap(), CString::new(target).unwrap());
        let (mut code, mut err) = (null_mut(), null_mut());
        const OPTIMIZE_MAX: u32 = 1 << 15;
        let hr = unsafe {
            compile(src.as_ptr().cast(), src.len(), c"glass.hlsl".as_ptr().cast(), null_mut(),
                null_mut(), e.as_ptr().cast(), t.as_ptr().cast(), OPTIMIZE_MAX, 0, &mut code, &mut err)
        };
        if hr < 0 {
            let msg = if err.is_null() { String::new() } else { String::from_utf8_lossy(&unsafe { bytes(err) }).into() };
            panic!("{entry}: {hr:#x}\n{msg}");
        }
        fs::write(Path::new(&out).join(format!("{entry}.cso")), unsafe { bytes(code) }).unwrap();
    }
}

/// Wraps the icon and the manifest in a .res file, which saves needing the SDK's resource compiler.
fn icon(out: &str) {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    println!("cargo:rerun-if-changed=explorer/assets/icon.ico");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    fn entry(res: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
        res.extend((data.len() as u32).to_le_bytes());
        res.extend(32u32.to_le_bytes());
        for v in [0xffff, kind, 0xffff, id, 0, 0, 0x1030, 0x0409, 0, 0, 0, 0] {
            res.extend(v.to_le_bytes());
        }
        res.extend(data);
        res.resize(res.len().next_multiple_of(4), 0);
    }
    let mut res = vec![];
    entry(&mut res, 0, 0, &[]);
    // Group 1 is the dock's icon (the program's own), group 2 the file manager's.
    let mut image = 0u16;
    for (group_id, path) in [(1u16, "assets/icon.ico"), (2, "explorer/assets/icon.ico")] {
        let ico = fs::read(path).unwrap();
        // A group resource is the .ico header with file offsets replaced by resource ids.
        let mut group = ico[..6].to_vec();
        for i in 0..u16::from_le_bytes([ico[4], ico[5]]) {
            let e = &ico[6 + i as usize * 16..][..16];
            let at = |o: usize| u32::from_le_bytes(e[o..o + 4].try_into().unwrap()) as usize;
            image += 1;
            entry(&mut res, 3, image, &ico[at(12)..at(12) + at(8)]);
            group.extend(&e[..12]);
            group.extend(image.to_le_bytes());
        }
        entry(&mut res, 14, group_id, &group);
    }
    // The manifest picks the segment heap, which keeps far less memory around for later.
    entry(&mut res, 24, 1, &fs::read("assets/app.manifest").unwrap());
    let file = Path::new(out).join("icon.res");
    fs::write(&file, res).unwrap();
    println!("cargo:rustc-link-arg-bins={}", file.display());
    println!("cargo:rustc-link-arg-bins=/MANIFEST:NO"); // the linker would add its own
}
