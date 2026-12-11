use crate::WM_APP_RESTORE_ORIGINAL;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateRoundRectRgn, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint,
    FillRect, InvalidateRect, RoundRect, SelectObject, SetBkMode, SetTextColor, SetWindowRgn,
    BeginPaint, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, HFONT,
    PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetWindowLongPtrW, KillTimer, LoadCursorW, PostMessageW,
    RegisterClassW, SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    SystemParametersInfoW, CREATESTRUCTW, GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW, IDC_HAND,
    SPI_GETWORKAREA, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_CREATE, WM_DESTROY,
    WM_ERASEBKGND, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_PAINT,
    WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};

const BADGE_WIDTH: i32 = 348;
const BADGE_HEIGHT: i32 = 70;
const BADGE_MARGIN: i32 = 18;
const TIMER_HIDE_ID: usize = 1;
const HIDE_DELAY_MS: u32 = 3600;

const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWA_BORDER_COLOR: u32 = 34;
const DWMWCP_ROUND: u32 = 2;
const WM_MOUSELEAVE: u32 = 0x02A3;

const UNDO_RECT: RECT = RECT {
    left: BADGE_WIDTH - 76,
    top: 18,
    right: BADGE_WIDTH - 14,
    bottom: BADGE_HEIGHT - 18,
};

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn pt_in_rect(rc: &RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x <= rc.right && y >= rc.top && y <= rc.bottom
}

struct BadgeState {
    main_hwnd: HWND,
    title: String,
    detail: String,
    savings: Option<String>,
    can_undo: bool,
    hover_undo: bool,
    tracking_leave: bool,
    title_font: HFONT,
    detail_font: HFONT,
    pill_font: HFONT,
}

impl Drop for BadgeState {
    fn drop(&mut self) {
        unsafe {
            for f in [self.title_font, self.detail_font, self.pill_font] {
                if !f.is_null() {
                    DeleteObject(f);
                }
            }
        }
    }
}

pub struct CornerBadge {
    hwnd: HWND,
}

impl CornerBadge {
    pub fn new(main_hwnd: HWND) -> Result<Self, String> {
        let hinstance = unsafe { GetModuleHandleW(null()) };
        let class_name = to_wide_null("ClipOxideBadgeWindow");

        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(badge_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
        };
        unsafe {
            RegisterClassW(&wc);
        }

        let state = Box::new(BadgeState {
            main_hwnd,
            title: String::new(),
            detail: String::new(),
            savings: None,
            can_undo: false,
            hover_undo: false,
            tracking_leave: false,
            title_font: null_mut(),
            detail_font: null_mut(),
            pill_font: null_mut(),
        });
        let state_ptr = Box::into_raw(state);

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name.as_ptr(),
                null(),
                WS_POPUP,
                0,
                0,
                BADGE_WIDTH,
                BADGE_HEIGHT,
                null_mut(),
                null_mut(),
                hinstance,
                state_ptr as *const core::ffi::c_void,
            )
        };

        if hwnd.is_null() {
            unsafe {
                drop(Box::from_raw(state_ptr));
            }
            return Err("Failed to create corner badge window".to_string());
        }

        unsafe {
            let corner_pref = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner_pref as *const u32 as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let border = rgb(48, 52, 72);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &border as *const COLORREF as *const core::ffi::c_void,
                std::mem::size_of::<COLORREF>() as u32,
            );
            let rgn = CreateRoundRectRgn(0, 0, BADGE_WIDTH + 1, BADGE_HEIGHT + 1, 16, 16);
            if !rgn.is_null() && SetWindowRgn(hwnd, rgn, 1) == 0 {
                DeleteObject(rgn);
            }
        }

        Ok(Self { hwnd })
    }

    pub fn show(&self, title: &str, detail: &str, savings: Option<&str>, can_undo: bool) {
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut BadgeState;
            if !ptr.is_null() {
                let state = &mut *ptr;
                state.title = title.to_string();
                state.detail = detail.to_string();
                state.savings = savings.map(ToString::to_string);
                state.can_undo = can_undo;
                state.hover_undo = false;
            }

            let mut work_area = RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            };
            SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                &mut work_area as *mut RECT as *mut core::ffi::c_void,
                0,
            );
            let x = work_area.right - BADGE_WIDTH - BADGE_MARGIN;
            let y = work_area.bottom - BADGE_HEIGHT - BADGE_MARGIN;

            SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                x,
                y,
                BADGE_WIDTH,
                BADGE_HEIGHT,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            InvalidateRect(self.hwnd, null(), 0);
            KillTimer(self.hwnd, TIMER_HIDE_ID);
            SetTimer(self.hwnd, TIMER_HIDE_ID, HIDE_DELAY_MS, None);
        }
    }

    pub fn hide(&self) {
        unsafe {
            KillTimer(self.hwnd, TIMER_HIDE_ID);
            ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

unsafe fn create_ui_font(height: i32, weight: i32) -> HFONT {
    let face = to_wide_null("Segoe UI");
    CreateFontW(
        height, 0, 0, 0, weight, 0, 0, 0, 0, 0, 0, 0, 0, face.as_ptr(),
    )
}

unsafe fn paint_badge(hdc: windows_sys::Win32::Graphics::Gdi::HDC, state: &BadgeState) {
    let mem_dc = CreateCompatibleDC(hdc);
    let mem_bmp = CreateCompatibleBitmap(hdc, BADGE_WIDTH, BADGE_HEIGHT);
    let old_bmp = SelectObject(mem_dc, mem_bmp);

    let full_rect = RECT {
        left: 0,
        top: 0,
        right: BADGE_WIDTH,
        bottom: BADGE_HEIGHT,
    };
    let bg_brush = CreateSolidBrush(rgb(19, 20, 27));
    FillRect(mem_dc, &full_rect, bg_brush);
    DeleteObject(bg_brush);

    // Subtle glass card border
    let border_pen = CreatePen(PS_SOLID, 1, rgb(46, 49, 68));
    let card_brush = CreateSolidBrush(rgb(19, 20, 27));
    let old_pen = SelectObject(mem_dc, border_pen);
    let old_brush = SelectObject(mem_dc, card_brush);
    RoundRect(mem_dc, 0, 0, BADGE_WIDTH, BADGE_HEIGHT, 16, 16);
    SelectObject(mem_dc, old_pen);
    SelectObject(mem_dc, old_brush);
    DeleteObject(border_pen);
    DeleteObject(card_brush);

    // Indigo accent dot
    let dot_pen = CreatePen(PS_SOLID, 1, rgb(99, 102, 241));
    let dot_brush = CreateSolidBrush(rgb(99, 102, 241));
    let p = SelectObject(mem_dc, dot_pen);
    let b = SelectObject(mem_dc, dot_brush);
    Ellipse(mem_dc, 16, 19, 24, 27);
    SelectObject(mem_dc, p);
    SelectObject(mem_dc, b);
    DeleteObject(dot_pen);
    DeleteObject(dot_brush);

    SetBkMode(mem_dc, TRANSPARENT as i32);

    let text_right = if state.can_undo {
        UNDO_RECT.left - 12
    } else {
        BADGE_WIDTH - 16
    };

    let mut title_wide: Vec<u16> = state.title.encode_utf16().collect();
    let mut title_rect = RECT {
        left: 32,
        top: 12,
        right: text_right,
        bottom: 33,
    };
    let old_font = SelectObject(mem_dc, state.title_font);
    SetTextColor(mem_dc, rgb(199, 210, 254));
    DrawTextW(
        mem_dc,
        title_wide.as_mut_ptr(),
        title_wide.len() as i32,
        &mut title_rect,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );

    let savings_w = if state.savings.is_some() { 54 } else { 0 };
    let mut detail_wide: Vec<u16> = state.detail.encode_utf16().collect();
    let mut detail_rect = RECT {
        left: 16,
        top: 35,
        right: text_right - savings_w,
        bottom: 57,
    };
    SelectObject(mem_dc, state.detail_font);
    SetTextColor(mem_dc, rgb(241, 245, 249));
    DrawTextW(
        mem_dc,
        detail_wide.as_mut_ptr(),
        detail_wide.len() as i32,
        &mut detail_rect,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );

    if let Some(ref sav) = state.savings {
        let pill_rect = RECT {
            left: text_right - 50,
            top: 36,
            right: text_right,
            bottom: 56,
        };
        let pill_pen = CreatePen(PS_SOLID, 1, rgb(26, 77, 52));
        let pill_brush = CreateSolidBrush(rgb(18, 53, 36));
        let p = SelectObject(mem_dc, pill_pen);
        let b = SelectObject(mem_dc, pill_brush);
        RoundRect(
            mem_dc,
            pill_rect.left,
            pill_rect.top,
            pill_rect.right,
            pill_rect.bottom,
            10,
            10,
        );
        SelectObject(mem_dc, p);
        SelectObject(mem_dc, b);
        DeleteObject(pill_pen);
        DeleteObject(pill_brush);

        let mut sav_w: Vec<u16> = sav.encode_utf16().collect();
        let mut sav_rc = pill_rect;
        SelectObject(mem_dc, state.pill_font);
        SetTextColor(mem_dc, rgb(74, 222, 128));
        DrawTextW(
            mem_dc,
            sav_w.as_mut_ptr(),
            sav_w.len() as i32,
            &mut sav_rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    }

    if state.can_undo {
        let btn_fill = if state.hover_undo {
            rgb(62, 68, 98)
        } else {
            rgb(38, 41, 59)
        };
        let btn_pen = CreatePen(PS_SOLID, 1, rgb(99, 102, 241));
        let btn_brush = CreateSolidBrush(btn_fill);
        let p = SelectObject(mem_dc, btn_pen);
        let b = SelectObject(mem_dc, btn_brush);
        RoundRect(
            mem_dc,
            UNDO_RECT.left,
            UNDO_RECT.top,
            UNDO_RECT.right,
            UNDO_RECT.bottom,
            10,
            10,
        );
        SelectObject(mem_dc, p);
        SelectObject(mem_dc, b);
        DeleteObject(btn_pen);
        DeleteObject(btn_brush);

        let mut undo_txt: Vec<u16> = "Undo".encode_utf16().collect();
        let mut undo_rc = UNDO_RECT;
        SelectObject(mem_dc, state.title_font);
        SetTextColor(mem_dc, rgb(255, 255, 255));
        DrawTextW(
            mem_dc,
            undo_txt.as_mut_ptr(),
            undo_txt.len() as i32,
            &mut undo_rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    }

    SelectObject(mem_dc, old_font);
    BitBlt(hdc, 0, 0, BADGE_WIDTH, BADGE_HEIGHT, mem_dc, 0, 0, SRCCOPY);
    SelectObject(mem_dc, old_bmp);
    DeleteObject(mem_bmp);
    DeleteDC(mem_dc);
}

unsafe extern "system" fn badge_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            let cs = &*(lparam as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            1
        }
        WM_CREATE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut BadgeState;
            if !ptr.is_null() {
                (*ptr).title_font = create_ui_font(-13, 600);
                (*ptr).detail_font = create_ui_font(-14, 500);
                (*ptr).pill_font = create_ui_font(-12, 600);
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_TIMER => {
            if wparam == TIMER_HIDE_ID {
                KillTimer(hwnd, TIMER_HIDE_ID);
                ShowWindow(hwnd, SW_HIDE);
            }
            0
        }
        WM_MOUSEMOVE => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut BadgeState;
            if !ptr.is_null() {
                let state = &mut *ptr;
                if !state.tracking_leave {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    TrackMouseEvent(&mut tme);
                    state.tracking_leave = true;
                }
                let hovering = state.can_undo && pt_in_rect(&UNDO_RECT, x, y);
                if hovering != state.hover_undo {
                    state.hover_undo = hovering;
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        WM_MOUSELEAVE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut BadgeState;
            if !ptr.is_null() {
                let state = &mut *ptr;
                state.tracking_leave = false;
                if state.hover_undo {
                    state.hover_undo = false;
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        WM_SETCURSOR => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut BadgeState;
            if !ptr.is_null() && (*ptr).hover_undo {
                SetCursor(LoadCursorW(null_mut(), IDC_HAND));
                return 1;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONUP => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut BadgeState;
            if !ptr.is_null() {
                let state = &*ptr;
                let pt = POINT { x, y };
                let clicked_undo = state.can_undo && pt_in_rect(&UNDO_RECT, pt.x, pt.y);
                KillTimer(hwnd, TIMER_HIDE_ID);
                ShowWindow(hwnd, SW_HIDE);
                if clicked_undo {
                    PostMessageW(state.main_hwnd, WM_APP_RESTORE_ORIGINAL, 0, 0);
                }
            }
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut BadgeState;
            if !ptr.is_null() && !hdc.is_null() {
                paint_badge(hdc, &*ptr);
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_DESTROY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut BadgeState;
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
