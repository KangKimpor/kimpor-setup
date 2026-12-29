//! Windows 11 custom-drawn floating context menu (with top icon bar: Cut, Copy, Rename, Share, Delete)
//! + native system `IContextMenu` ("Show more options") hosting third-party shell extensions
//! + command bar dropdown menus (New, Sort, View, More).

use crate::render::{pt_in_rect, rect, Renderer, TextAlign, TextWeight};
use crate::theme::{apply_window_backdrop, Theme};
use std::cell::RefCell;
use windows::core::{w, Interface, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TRACKMOUSEEVENT, TME_LEAVE, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_SFObject, BHID_SFUIObject, IContextMenu, IContextMenu2, IContextMenu3, IShellFolder,
    IShellItem, SHCreateItemFromParsingName, SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
    CMF_EXPLORE, CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFOEX, SEE_MASK_UNICODE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW,
    GetMessageW, GetWindowLongPtrW, PostQuitMessage, RegisterClassExW, SetForegroundWindow,
    SetWindowLongPtrW, ShowWindow, TrackPopupMenuEx, TranslateMessage, CS_DROPSHADOW, CS_HREDRAW,
    CS_VREDRAW, GWLP_USERDATA, MSG, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, TPM_LEFTALIGN, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, WM_ACTIVATE, WM_CREATE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_KILLFOCUS,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MEASUREITEM, WM_MENUCHAR, WM_MOUSEMOVE, WM_PAINT, WM_QUIT,
    WM_RBUTTONUP, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

#[derive(Clone, Debug)]
pub struct MenuActionIcon {
    pub id: u32,
    pub glyph: char,
    pub tooltip: &'static str,
    pub enabled: bool,
}

#[derive(Clone, Debug)]
pub enum MenuEntry {
    Item {
        id: u32,
        glyph: Option<char>,
        label: String,
        shortcut: &'static str,
        checked: bool,
        enabled: bool,
    },
    Separator,
}

#[derive(Clone, Debug)]
pub struct PopupMenuSpec {
    pub top_icons: Vec<MenuActionIcon>,
    pub entries: Vec<MenuEntry>,
}

struct PopupState {
    spec: PopupMenuSpec,
    theme: Theme,
    renderer: Option<Renderer>,
    width_dip: f32,
    height_dip: f32,
    dpi: f32,
    icon_rects: Vec<D2D_RECT_F>,
    row_rects: Vec<(usize, D2D_RECT_F)>,
    hover_icon: Option<usize>,
    hover_row: Option<usize>,
    selected_id: Option<u32>,
    closed: bool,
}

const MENU_CLASS: PCWSTR = w!("KimporExplorerPopupMenu");
const MENU_PAD: f32 = 6.0;
const ICON_BAR_H: f32 = 44.0;
const ROW_H: f32 = 32.0;
const SEP_H: f32 = 9.0;

fn register_menu_class() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DROPSHADOW,
            lpfnWndProc: Some(menu_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: MENU_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });
}

/// Shows our Windows 11 styled popup menu at screen coordinates `(screen_x, screen_y)` and returns
/// the chosen action ID (or `None` if dismissed).
pub fn show_win11_menu(
    owner: HWND,
    screen_x: i32,
    screen_y: i32,
    spec: PopupMenuSpec,
    theme: Theme,
) -> Option<u32> {
    register_menu_class();

    let dpi = unsafe { GetDpiForWindow(owner) }.max(96) as f32;
    let scale = dpi / 96.0;

    let width_dip = if spec.top_icons.is_empty() { 232.0 } else { 268.0 };
    let mut y = MENU_PAD;
    let mut icon_rects = Vec::new();
    if !spec.top_icons.is_empty() {
        let count = spec.top_icons.len();
        let btn_w = ((width_dip - MENU_PAD * 2.0) / count as f32).min(46.0);
        let mut ix = MENU_PAD;
        for _ in 0..count {
            icon_rects.push(rect(ix, y, btn_w - 2.0, ICON_BAR_H - 6.0));
            ix += btn_w;
        }
        y += ICON_BAR_H + 4.0;
    }

    let mut row_rects = Vec::new();
    for (idx, entry) in spec.entries.iter().enumerate() {
        match entry {
            MenuEntry::Separator => y += SEP_H,
            MenuEntry::Item { .. } => {
                row_rects.push((idx, rect(MENU_PAD, y, width_dip - MENU_PAD * 2.0, ROW_H)));
                y += ROW_H;
            }
        }
    }
    let height_dip = y + MENU_PAD;

    let w_px = (width_dip * scale).ceil() as i32;
    let h_px = (height_dip * scale).ceil() as i32;

    // Keep popup inside monitor work area.
    let (mut px, mut py) = (screen_x, screen_y);
    unsafe {
        let mon = MonitorFromPoint(POINT { x: screen_x, y: screen_y }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let wa: RECT = mi.rcWork;
            if px + w_px > wa.right {
                px = (wa.right - w_px).max(wa.left);
            }
            if py + h_px > wa.bottom {
                py = (screen_y - h_px).max(wa.top);
            }
        }
    }

    let state = Box::new(PopupState {
        spec,
        theme,
        renderer: None,
        width_dip,
        height_dip,
        dpi,
        icon_rects,
        row_rects,
        hover_icon: None,
        hover_row: None,
        selected_id: None,
        closed: false,
    });
    let state_ptr = Box::into_raw(state);

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            MENU_CLASS,
            PCWSTR::null(),
            WS_POPUP,
            px,
            py,
            w_px,
            h_px,
            Some(owner),
            None,
            Some(hinst.into()),
            Some(state_ptr.cast()),
        ) else {
            let _ = Box::from_raw(state_ptr);
            return None;
        };

        let _ = apply_window_backdrop(hwnd, theme.dark);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetForegroundWindow(hwnd);
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);

        // Modal popup loop that exits cleanly on click, Escape, focus loss, or WM_QUIT.
        // Never swallows WM_QUIT (fixes #20).
        let mut msg = MSG::default();
        while !(*state_ptr).closed {
            let ret = GetMessageW(&mut msg, None, 0, 0);
            if ret.0 == 0 {
                PostQuitMessage(msg.wParam.0 as i32);
                break;
            }
            if ret.0 < 0 {
                break;
            }
            if msg.message == WM_QUIT {
                PostQuitMessage(msg.wParam.0 as i32);
                break;
            }
            if msg.message == WM_LBUTTONDOWN || msg.message == WM_RBUTTONUP {
                if msg.hwnd != hwnd {
                    (*state_ptr).closed = true;
                    break;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let chosen = (*state_ptr).selected_id;
        let _ = DestroyWindow(hwnd);
        let _ = Box::from_raw(state_ptr);
        let _ = SetForegroundWindow(owner);
        chosen
    }
}

unsafe extern "system" fn menu_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW);
        let ptr = cs.lpCreateParams as *mut PopupState;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        if !ptr.is_null() {
            let st = &mut *ptr;
            let w_px = (st.width_dip * st.dpi / 96.0).ceil() as u32;
            let h_px = (st.height_dip * st.dpi / 96.0).ceil() as u32;
            st.renderer = Renderer::new(hwnd, w_px, h_px, st.dpi, false).ok();
        }
        return LRESULT(0);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PopupState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
            let _ = windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps);
            paint_menu(st);
            let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
            let x = (lparam.0 & 0xFFFF) as i16 as f32 * 96.0 / st.dpi;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 * 96.0 / st.dpi;
            let old_i = st.hover_icon;
            let old_r = st.hover_row;
            st.hover_icon = st.icon_rects.iter().position(|&r| pt_in_rect(x, y, r));
            st.hover_row = st.row_rects.iter().position(|&(_, r)| pt_in_rect(x, y, r));
            if old_i != st.hover_icon || old_r != st.hover_row {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            st.hover_icon = None;
            st.hover_row = None;
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 * 96.0 / st.dpi;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 * 96.0 / st.dpi;
            if let Some(idx) = st.icon_rects.iter().position(|&r| pt_in_rect(x, y, r)) {
                if let Some(icon) = st.spec.top_icons.get(idx) {
                    if icon.enabled {
                        st.selected_id = Some(icon.id);
                        st.closed = true;
                    }
                }
            } else if let Some(pos) = st.row_rects.iter().position(|&(_, r)| pt_in_rect(x, y, r)) {
                let entry_idx = st.row_rects[pos].0;
                if let MenuEntry::Item { id, enabled: true, .. } = &st.spec.entries[entry_idx] {
                    st.selected_id = Some(*id);
                    st.closed = true;
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                st.closed = true;
            } else if vk == VK_DOWN.0 && !st.row_rects.is_empty() {
                st.hover_icon = None;
                st.hover_row = Some(match st.hover_row {
                    Some(i) => (i + 1) % st.row_rects.len(),
                    None => 0,
                });
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
            } else if vk == VK_UP.0 && !st.row_rects.is_empty() {
                st.hover_icon = None;
                st.hover_row = Some(match st.hover_row {
                    Some(0) | None => st.row_rects.len() - 1,
                    Some(i) => i - 1,
                });
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
            } else if vk == VK_RETURN.0 {
                if let Some(pos) = st.hover_row {
                    let entry_idx = st.row_rects[pos].0;
                    if let MenuEntry::Item { id, enabled: true, .. } = &st.spec.entries[entry_idx] {
                        st.selected_id = Some(*id);
                        st.closed = true;
                    }
                }
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                st.closed = true;
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            st.closed = true;
            LRESULT(0)
        }
        WM_DESTROY => {
            st.renderer = None;
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn paint_menu(st: &mut PopupState) {
    let Some(r) = st.renderer.as_mut() else { return };
    let t = st.theme;
    r.begin_draw();
    r.clear(t.menu_bg);
    r.stroke_rounded_rect(
        rect(0.5, 0.5, st.width_dip - 1.0, st.height_dip - 1.0),
        7.0,
        t.border,
        1.0,
    );

    // Top action icon row (Cut, Copy, Rename, Share, Delete)
    if !st.spec.top_icons.is_empty() {
        for (i, icon) in st.spec.top_icons.iter().enumerate() {
            let ir = st.icon_rects[i];
            if st.hover_icon == Some(i) && icon.enabled {
                r.fill_rounded_rect(ir, 5.0, t.item_hover);
            }
            let col = if icon.enabled { t.text_primary } else { t.text_disabled };
            r.draw_glyph(icon.glyph, rect(ir.left, ir.top + 2.0, ir.right - ir.left, 20.0), 15.0, col);
            r.draw_text(
                icon.tooltip,
                rect(ir.left, ir.top + 22.0, ir.right - ir.left, 14.0),
                9.5,
                TextWeight::Normal,
                if icon.enabled { t.text_secondary } else { t.text_disabled },
                TextAlign::Center,
                false,
                true,
            );
        }
        let sep_y = MENU_PAD + ICON_BAR_H;
        r.draw_line(MENU_PAD, sep_y, st.width_dip - MENU_PAD, sep_y, t.border, 1.0);
    }

    // Menu rows & separators
    let mut y = MENU_PAD + if st.spec.top_icons.is_empty() { 0.0 } else { ICON_BAR_H + 4.0 };
    let mut row_pos = 0usize;
    for entry in &st.spec.entries {
        match entry {
            MenuEntry::Separator => {
                let sy = y + SEP_H * 0.5;
                r.draw_line(MENU_PAD + 4.0, sy, st.width_dip - MENU_PAD - 4.0, sy, t.border, 1.0);
                y += SEP_H;
            }
            MenuEntry::Item {
                glyph,
                label,
                shortcut,
                checked,
                enabled,
                ..
            } => {
                let rr = rect(MENU_PAD, y, st.width_dip - MENU_PAD * 2.0, ROW_H);
                if st.hover_row == Some(row_pos) && *enabled {
                    r.fill_rounded_rect(rr, 5.0, t.item_hover);
                }
                let col = if *enabled { t.text_primary } else { t.text_disabled };
                if *checked {
                    r.draw_glyph('\u{E73E}', rect(rr.left + 8.0, rr.top, 20.0, ROW_H), 12.0, t.accent);
                } else if let Some(g) = glyph {
                    r.draw_glyph(*g, rect(rr.left + 8.0, rr.top, 20.0, ROW_H), 14.0, col);
                }
                let shortcut_w = if shortcut.is_empty() { 0.0 } else { 68.0 };
                r.draw_text(
                    label,
                    rect(rr.left + 34.0, rr.top, rr.right - rr.left - 40.0 - shortcut_w, ROW_H),
                    13.0,
                    TextWeight::Normal,
                    col,
                    TextAlign::Left,
                    false,
                    true,
                );
                if !shortcut.is_empty() {
                    r.draw_text(
                        shortcut,
                        rect(rr.right - shortcut_w - 8.0, rr.top, shortcut_w, ROW_H),
                        11.5,
                        TextWeight::Normal,
                        t.text_secondary,
                        TextAlign::Right,
                        false,
                        true,
                    );
                }
                row_pos += 1;
                y += ROW_H;
            }
        }
    }

    r.end_draw();
}

thread_local! {
    static ACTIVE_ICM2: RefCell<Option<IContextMenu2>> = const { RefCell::new(None) };
    static ACTIVE_ICM3: RefCell<Option<IContextMenu3>> = const { RefCell::new(None) };
}

/// Forwarded from main window's WndProc while the native system `IContextMenu` is open,
/// so owner-drawn shell extension items (7-Zip, Git, Open With submenu, etc.) render properly!
pub fn handle_shell_menu_message(msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if !matches!(
        msg,
        windows::Win32::UI::WindowsAndMessaging::WM_INITMENUPOPUP
            | windows::Win32::UI::WindowsAndMessaging::WM_DRAWITEM
            | WM_MEASUREITEM
            | WM_MENUCHAR
    ) {
        return None;
    }
    let mut handled = None;
    ACTIVE_ICM3.with(|cell| {
        if let Some(cm3) = cell.borrow().as_ref() {
            let mut lres = LRESULT(0);
            unsafe {
                if cm3.HandleMenuMsg2(msg, wparam, lparam, Some(&mut lres)).is_ok() {
                    handled = Some(lres);
                }
            }
        }
    });
    if handled.is_some() {
        return handled;
    }
    ACTIVE_ICM2.with(|cell| {
        if let Some(cm2) = cell.borrow().as_ref() {
            unsafe {
                if cm2.HandleMenuMsg(msg, wparam, lparam).is_ok() {
                    handled = Some(LRESULT(0));
                }
            }
        }
    });
    handled
}

/// Hosts the real Windows system `IContextMenu` ("Show more options") for one or more shell items,
/// so third-party shell extensions (7-Zip, Git, VS Code, Extract All, etc.) work natively.
pub fn show_system_context_menu(hwnd: HWND, parsing_names: &[String], screen_x: i32, screen_y: i32) {
    if parsing_names.is_empty() {
        return;
    }
    unsafe {
        let cm: IContextMenu = if parsing_names.len() == 1 {
            let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                &HSTRING::from(parsing_names[0].as_str()),
                None,
            ) else {
                return;
            };
            let Ok(m) = item.BindToHandler(None, &BHID_SFUIObject) else {
                return;
            };
            m
        } else {
            let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(parsing_names.len());
            for p in parsing_names {
                let mut pidl = std::ptr::null_mut();
                if SHParseDisplayName(&HSTRING::from(p.as_str()), None, &mut pidl, 0, None).is_ok()
                    && !pidl.is_null()
                {
                    pidls.push(pidl);
                }
            }
            if pidls.is_empty() {
                return;
            }
            let const_pidls: Vec<*const ITEMIDLIST> =
                pidls.iter().map(|&p| p as *const ITEMIDLIST).collect();
            let bound = SHCreateShellItemArrayFromIDLists(&const_pidls)
                .and_then(|arr| arr.BindToHandler::<_, IContextMenu>(None, &BHID_SFUIObject));
            for p in pidls {
                CoTaskMemFree(Some(p.cast()));
            }
            let Ok(m) = bound else { return };
            m
        };

        track_and_invoke_icontextmenu(hwnd, &cm, screen_x, screen_y);
    }
}

/// Hosts the real Windows folder BACKGROUND `IContextMenu` ("Show more options" on empty folder
/// area) via `IShellFolder::CreateViewObject::<IContextMenu>(hwnd)` so users get View/Sort/New/
/// Open in Terminal/Properties rather than the folder object's own Cut/Delete menu (fixes #35).
pub fn show_background_system_context_menu(
    hwnd: HWND,
    folder_parsing_name: &str,
    screen_x: i32,
    screen_y: i32,
) {
    unsafe {
        let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(
            &HSTRING::from(folder_parsing_name),
            None,
        ) else {
            return;
        };
        let Ok(folder) = item.BindToHandler::<_, IShellFolder>(None, &BHID_SFObject) else {
            return;
        };
        let Ok(cm) = folder.CreateViewObject::<IContextMenu>(hwnd) else {
            return;
        };
        track_and_invoke_icontextmenu(hwnd, &cm, screen_x, screen_y);
    }
}

unsafe fn track_and_invoke_icontextmenu(
    hwnd: HWND,
    cm: &IContextMenu,
    screen_x: i32,
    screen_y: i32,
) {
    let Ok(hmenu) = CreatePopupMenu() else { return };
    const FIRST_ID: u32 = 1;
    const LAST_ID: u32 = 0x7FFF;
    if cm
        .QueryContextMenu(hmenu, 0, FIRST_ID, LAST_ID, CMF_NORMAL | CMF_EXPLORE)
        .is_err()
    {
        let _ = DestroyMenu(hmenu);
        return;
    }

    ACTIVE_ICM2.with(|c| *c.borrow_mut() = cm.cast::<IContextMenu2>().ok());
    ACTIVE_ICM3.with(|c| *c.borrow_mut() = cm.cast::<IContextMenu3>().ok());

    let cmd = TrackPopupMenuEx(
        hmenu,
        (TPM_RETURNCMD | TPM_LEFTALIGN | TPM_RIGHTBUTTON).0,
        screen_x,
        screen_y,
        hwnd,
        None,
    );

    ACTIVE_ICM2.with(|c| *c.borrow_mut() = None);
    ACTIVE_ICM3.with(|c| *c.borrow_mut() = None);

    if cmd.0 > 0 {
        let offset = (cmd.0 as u32).saturating_sub(FIRST_ID);
        let ici = CMINVOKECOMMANDINFOEX {
            cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: SEE_MASK_UNICODE | CMIC_MASK_PTINVOKE,
            hwnd,
            lpVerb: PCSTR(offset as usize as *const u8),
            lpVerbW: PCWSTR(offset as usize as *const u16),
            nShow: SW_SHOWNORMAL.0,
            ptInvoke: POINT { x: screen_x, y: screen_y },
            ..Default::default()
        };
        let _ = cm.InvokeCommand((&ici as *const CMINVOKECOMMANDINFOEX).cast());
    }

    let _ = DestroyMenu(hmenu);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression test for #35: folder background IContextMenu uses IShellFolder::CreateViewObject
    /// and populates real folder-background commands without crashing.
    #[test]
    fn regression_35_background_shell_context_menu_queries_folder_view_object() {
        let dir = std::env::temp_dir().join(format!("kimpor-reg35-bg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
            let item: IShellItem =
                SHCreateItemFromParsingName(&HSTRING::from(dir.as_os_str()), None).unwrap();
            let folder: IShellFolder = item.BindToHandler(None, &BHID_SFObject).unwrap();
            let cm: IContextMenu = folder.CreateViewObject(HWND::default()).unwrap();
            let hmenu = CreatePopupMenu().unwrap();
            let res = cm.QueryContextMenu(hmenu, 0, 1, 0x7FFF, CMF_NORMAL | CMF_EXPLORE);
            assert!(res.is_ok(), "QueryContextMenu on folder background failed: {res:?}");
            let count = windows::Win32::UI::WindowsAndMessaging::GetMenuItemCount(Some(hmenu));
            assert!(count > 0, "expected background menu items, got {count}");
            let _ = DestroyMenu(hmenu);
            windows::Win32::System::Com::CoUninitialize();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
