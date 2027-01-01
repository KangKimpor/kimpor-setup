//! Draws the Windows 11 acrylic of a surface over a picture of a desktop, with the shader the Dock uses, into a file: to compare it
//! with a picture of the real taskbar. Raw BGRA in, raw BGRA out; no window, nothing on the screen.
//!
//! `win_acrylic_shot <desktop.bgra> <width> <height> <x> <y> <w> <h> <scale> <bar|panel> <dark|light> <out.bgra>`

fn main() -> Result<(), String> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() != 11 {
        return Err("11 arguments, see the head of this file".into());
    }
    let n = |i: usize| a[i].parse::<u32>().map_err(|e| format!("{}: {e}", a[i]));
    let src = std::fs::read(&a[0]).map_err(|e| format!("{}: {e}", a[0]))?;
    let scale: f32 = a[7].parse().map_err(|e| format!("{}: {e}", a[7]))?;
    let dark = a[9] == "dark";
    let look = if a[8] == "bar" { rf_glass::WinAcrylic::taskbar(dark, None) } else { rf_glass::WinAcrylic::panel(dark) };
    let rect = (n(3)? as i32, n(4)? as i32, n(5)?, n(6)?);
    let out = rf_glass::render_offscreen_win_acrylic(&src, n(1)?, n(2)?, rect, 0.0, scale, look)?;
    std::fs::write(&a[10], out).map_err(|e| format!("{}: {e}", a[10]))
}
