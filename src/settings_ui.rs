use crate::clipboard;
use crate::config::{sync_autostart, Config, OutputFormat, ResizeMode};
use crate::text_handler;
use crate::{trim_working_set, WM_APP_CONFIG_UPDATED};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect, GetDC,
    GetDeviceCaps, InvalidateRect, ReleaseDC, RoundRect, SelectObject, SetBkMode, SetTextColor,
    DT_CENTER, DT_LEFT, DT_PATH_ELLIPSIS, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, HDC, HFONT,
    LOGPIXELSX, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect,
    GetSystemMetrics, GetWindowLongPtrW, LoadCursorW, LoadImageW, PostMessageW, RegisterClassW,
    SendMessageW, SetCursor, SetForegroundWindow, SetWindowLongPtrW, ShowWindow, CREATESTRUCTW,
    GWLP_USERDATA, HICON, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, IMAGE_ICON, LR_DEFAULTSIZE,
    SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, WM_CREATE, WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_PAINT, WM_SETCURSOR, WM_SETICON, WNDCLASSW,
    WS_CAPTION, WS_OVERLAPPED, WS_SYSMENU, WS_VISIBLE,
};

const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
const DWMWA_BORDER_COLOR: u32 = 34;
const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
const DWMWCP_ROUND: u32 = 2;
const DWMSBT_MAINWINDOW: u32 = 2;
const WM_MOUSELEAVE: u32 = 0x02A3;

const LOGICAL_W: i32 = 430;
const LOGICAL_H: i32 = 510;
const TAB_Y_OFFSET: i32 = 38;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn pt_in_rect(rc: &RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x <= rc.right && y >= rc.top && y <= rc.bottom
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Images,
    TextToFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitZone {
    None,
    TabImages,
    TabText,
    // Images tab
    FmtWebP,
    FmtJpeg,
    FmtPng,
    Slider,
    ResizeOff,
    ResizePct,
    ResizeMax,
    StepperMinus,
    StepperPlus,
    Preset(usize),
    ToggleEnabled,
    ToggleBadge,
    ToggleAutostart,
    // Text tab
    ToggleTextEnabled,
    ToggleAutoMatch,
    BtnBrowseProject,
    CharsMinus,
    CharsPlus,
    CharsPreset(usize),
    LinesMinus,
    LinesPlus,
    LinesPreset(usize),
    // Footer
    BtnFolder,
    BtnCancel,
    BtnSave,
}

struct SettingsUiState {
    main_hwnd: HWND,
    shared_config: Arc<Mutex<Config>>,
    active_hwnd_slot: Arc<Mutex<Option<isize>>>,
    draft: Config,
    tab: SettingsTab,
    scale: f32,
    hover: HitZone,
    dragging_slider: bool,
    tracking_leave: bool,
    font_title: HFONT,
    font_sub: HFONT,
    font_section: HFONT,
    font_body: HFONT,
    font_small: HFONT,
}

impl Drop for SettingsUiState {
    fn drop(&mut self) {
        unsafe {
            for f in [
                self.font_title,
                self.font_sub,
                self.font_section,
                self.font_body,
                self.font_small,
            ] {
                if !f.is_null() {
                    DeleteObject(f);
                }
            }
        }
    }
}

impl SettingsUiState {
    #[inline]
    fn s(&self, v: i32) -> i32 {
        ((v as f32) * self.scale).round() as i32
    }

    fn rect(&self, l: i32, t: i32, r: i32, b: i32) -> RECT {
        RECT {
            left: self.s(l),
            top: self.s(t),
            right: self.s(r),
            bottom: self.s(b),
        }
    }

    fn slider_track_rect(&self) -> RECT {
        self.rect(36, 146 + TAB_Y_OFFSET, 336, 174 + TAB_Y_OFFSET)
    }

    fn resize_preset_values(&self) -> [u32; 3] {
        match self.draft.resize_mode {
            ResizeMode::Percentage => [50, 75, 85],
            ResizeMode::MaxDimension => [1280, 1920, 2560],
            ResizeMode::None => [0, 0, 0],
        }
    }

    fn char_presets() -> [usize; 3] {
        [1000, 1500, 3000]
    }

    fn line_presets() -> [usize; 3] {
        [20, 30, 50]
    }

    fn hit_test(&self, x: i32, y: i32) -> HitZone {
        let common: &[(HitZone, RECT)] = &[
            (HitZone::TabImages, self.rect(20, 64, 211, 94)),
            (HitZone::TabText, self.rect(219, 64, 410, 94)),
            (HitZone::BtnFolder, self.rect(20, 458, 142, 492)),
            (HitZone::BtnCancel, self.rect(240, 458, 320, 492)),
            (HitZone::BtnSave, self.rect(330, 458, 410, 492)),
        ];
        for (zone, rc) in common {
            if pt_in_rect(rc, x, y) {
                return *zone;
            }
        }

        match self.tab {
            SettingsTab::Images => {
                let y0 = TAB_Y_OFFSET;
                let zones: &[(HitZone, RECT)] = &[
                    (HitZone::FmtWebP, self.rect(36, 98 + y0, 152, 130 + y0)),
                    (HitZone::FmtJpeg, self.rect(156, 98 + y0, 272, 130 + y0)),
                    (HitZone::FmtPng, self.rect(276, 98 + y0, 394, 130 + y0)),
                    (HitZone::ResizeOff, self.rect(36, 212 + y0, 152, 244 + y0)),
                    (HitZone::ResizePct, self.rect(156, 212 + y0, 272, 244 + y0)),
                    (HitZone::ResizeMax, self.rect(276, 212 + y0, 394, 244 + y0)),
                    (HitZone::ToggleEnabled, self.rect(348, 304 + y0, 396, 332 + y0)),
                    (HitZone::ToggleBadge, self.rect(348, 338 + y0, 396, 366 + y0)),
                    (HitZone::ToggleAutostart, self.rect(348, 372 + y0, 396, 400 + y0)),
                ];
                for (zone, rc) in zones {
                    if pt_in_rect(rc, x, y) {
                        return *zone;
                    }
                }
                if self.draft.format != OutputFormat::Png
                    && pt_in_rect(&self.slider_track_rect(), x, y)
                {
                    return HitZone::Slider;
                }
                if self.draft.resize_mode != ResizeMode::None {
                    if pt_in_rect(&self.rect(36, 254 + y0, 66, 282 + y0), x, y) {
                        return HitZone::StepperMinus;
                    }
                    if pt_in_rect(&self.rect(144, 254 + y0, 174, 282 + y0), x, y) {
                        return HitZone::StepperPlus;
                    }
                    for i in 0..3 {
                        let l = 192 + (i as i32) * 68;
                        if pt_in_rect(&self.rect(l, 254 + y0, l + 62, 282 + y0), x, y) {
                            return HitZone::Preset(i);
                        }
                    }
                }
            }
            SettingsTab::TextToFile => {
                let zones: &[(HitZone, RECT)] = &[
                    (HitZone::ToggleTextEnabled, self.rect(348, 128, 396, 156)),
                    (HitZone::ToggleAutoMatch, self.rect(348, 162, 396, 190)),
                    (HitZone::BtnBrowseProject, self.rect(314, 232, 394, 264)),
                    (HitZone::CharsMinus, self.rect(98, 316, 126, 344)),
                    (HitZone::CharsPlus, self.rect(194, 316, 222, 344)),
                    (HitZone::LinesMinus, self.rect(98, 360, 126, 388)),
                    (HitZone::LinesPlus, self.rect(194, 360, 222, 388)),
                ];
                for (zone, rc) in zones {
                    if pt_in_rect(rc, x, y) {
                        return *zone;
                    }
                }
                for i in 0..3 {
                    let l = 234 + (i as i32) * 54;
                    if pt_in_rect(&self.rect(l, 316, l + 50, 344), x, y) {
                        return HitZone::CharsPreset(i);
                    }
                    if pt_in_rect(&self.rect(l, 360, l + 50, 388), x, y) {
                        return HitZone::LinesPreset(i);
                    }
                }
            }
        }

        HitZone::None
    }

    fn update_slider_from_x(&mut self, x: i32) {
        let track = self.slider_track_rect();
        let pad = self.s(8);
        let left = track.left + pad;
        let right = track.right - pad;
        let ratio = ((x - left) as f32 / (right - left).max(1) as f32).clamp(0.0, 1.0);
        let q = (10.0 + ratio * 90.0).round() as u8;
        self.draft.quality = q.clamp(10, 100);
    }
}

pub fn open_settings_window(
    main_hwnd: HWND,
    shared_config: Arc<Mutex<Config>>,
    active_hwnd_slot: Arc<Mutex<Option<isize>>>,
) {
    if let Ok(slot) = active_hwnd_slot.lock() {
        if let Some(existing_raw) = *slot {
            let existing = existing_raw as HWND;
            unsafe {
                ShowWindow(existing, SW_SHOW);
                SetForegroundWindow(existing);
            }
            return;
        }
    }

    let hinstance = unsafe { GetModuleHandleW(null()) };
    #[allow(clippy::manual_dangling_ptr)]
    let app_icon = unsafe {
        LoadImageW(
            hinstance,
            1usize as *const u16,
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE,
        ) as HICON
    };

    let class_name = to_wide_null("ClipOxideFluentSettings");
    let wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(settings_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: app_icon,
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class_name.as_ptr(),
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let dpi = unsafe {
        let hdc = GetDC(null_mut());
        let d = if hdc.is_null() {
            96
        } else {
            let v = GetDeviceCaps(hdc, LOGPIXELSX as i32);
            ReleaseDC(null_mut(), hdc);
            v
        };
        d.max(96)
    };
    let scale = dpi as f32 / 96.0;

    let draft = shared_config.lock().unwrap().clone();
    let state = Box::new(SettingsUiState {
        main_hwnd,
        shared_config,
        active_hwnd_slot: Arc::clone(&active_hwnd_slot),
        draft,
        tab: SettingsTab::Images,
        scale,
        hover: HitZone::None,
        dragging_slider: false,
        tracking_leave: false,
        font_title: null_mut(),
        font_sub: null_mut(),
        font_section: null_mut(),
        font_body: null_mut(),
        font_small: null_mut(),
    });
    let state_ptr = Box::into_raw(state);

    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE;
    let client_w = (LOGICAL_W as f32 * scale).round() as i32;
    let client_h = (LOGICAL_H as f32 * scale).round() as i32;
    let mut win_rc = RECT {
        left: 0,
        top: 0,
        right: client_w,
        bottom: client_h,
    };
    unsafe {
        AdjustWindowRectEx(&mut win_rc, style, 0, 0);
    }
    let win_w = win_rc.right - win_rc.left;
    let win_h = win_rc.bottom - win_rc.top;
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let x = ((screen_w - win_w) / 2).max(0);
    let y = ((screen_h - win_h) / 2).max(0);

    let title = to_wide_null("ClipOxide Settings");
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            style,
            x,
            y,
            win_w,
            win_h,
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
        return;
    }

    unsafe {
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let corner_pref: u32 = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner_pref as *const u32 as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let border: COLORREF = rgb(44, 48, 66);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border as *const COLORREF as *const core::ffi::c_void,
            std::mem::size_of::<COLORREF>() as u32,
        );
        let backdrop: u32 = DWMSBT_MAINWINDOW;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const u32 as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );

        if !app_icon.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, app_icon as isize);
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, app_icon as isize);
        }
    }

    if let Ok(mut slot) = active_hwnd_slot.lock() {
        *slot = Some(hwnd as isize);
    }
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
}

unsafe fn make_font(scale: f32, px: i32, weight: i32) -> HFONT {
    let face = to_wide_null("Segoe UI");
    let h = -((px as f32 * scale).round() as i32);
    CreateFontW(h, 0, 0, 0, weight, 0, 0, 0, 0, 0, 0, 0, 0, face.as_ptr())
}

unsafe fn draw_round_box(
    hdc: HDC,
    rc: &RECT,
    radius: i32,
    fill: COLORREF,
    border: COLORREF,
) {
    let pen = CreatePen(PS_SOLID, 1, border);
    let brush = CreateSolidBrush(fill);
    let old_pen = SelectObject(hdc, pen);
    let old_brush = SelectObject(hdc, brush);
    RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
    SelectObject(hdc, old_pen);
    SelectObject(hdc, old_brush);
    DeleteObject(pen);
    DeleteObject(brush);
}

unsafe fn draw_text_str(hdc: HDC, text: &str, rc: RECT, color: COLORREF, font: HFONT, flags: u32) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut r = rc;
    SelectObject(hdc, font);
    SetTextColor(hdc, color);
    DrawTextW(hdc, wide.as_mut_ptr(), wide.len() as i32, &mut r, flags);
}

unsafe fn draw_segment(
    hdc: HDC,
    rc: RECT,
    label: &str,
    active: bool,
    hovered: bool,
    radius: i32,
    font: HFONT,
) {
    let (fill, border, txt_color) = if active {
        (rgb(99, 102, 241), rgb(129, 140, 248), rgb(255, 255, 255))
    } else if hovered {
        (rgb(42, 46, 66), rgb(64, 70, 96), rgb(241, 245, 249))
    } else {
        (rgb(29, 32, 46), rgb(44, 48, 66), rgb(166, 174, 194))
    };
    draw_round_box(hdc, &rc, radius, fill, border);
    draw_text_str(
        hdc,
        label,
        rc,
        txt_color,
        font,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
}

unsafe fn draw_toggle(hdc: HDC, rc: RECT, on: bool, hovered: bool, scale: f32) {
    let track_w = (42.0 * scale).round() as i32;
    let track_h = (22.0 * scale).round() as i32;
    let tx = rc.right - track_w;
    let ty = rc.top + ((rc.bottom - rc.top) - track_h) / 2;
    let track_rc = RECT {
        left: tx,
        top: ty,
        right: tx + track_w,
        bottom: ty + track_h,
    };

    let (fill, border) = if on {
        if hovered {
            (rgb(115, 118, 247), rgb(148, 155, 252))
        } else {
            (rgb(99, 102, 241), rgb(129, 140, 248))
        }
    } else if hovered {
        (rgb(48, 52, 72), rgb(76, 82, 110))
    } else {
        (rgb(36, 40, 56), rgb(58, 63, 86))
    };
    draw_round_box(hdc, &track_rc, track_h, fill, border);

    let knob_d = (14.0 * scale).round() as i32;
    let pad = (track_h - knob_d) / 2;
    let kx = if on { tx + track_w - pad - knob_d } else { tx + pad };
    let ky = ty + pad;

    let k_pen = CreatePen(PS_SOLID, 1, rgb(255, 255, 255));
    let k_brush = CreateSolidBrush(rgb(255, 255, 255));
    let op = SelectObject(hdc, k_pen);
    let ob = SelectObject(hdc, k_brush);
    Ellipse(hdc, kx, ky, kx + knob_d, ky + knob_d);
    SelectObject(hdc, op);
    SelectObject(hdc, ob);
    DeleteObject(k_pen);
    DeleteObject(k_brush);
}

unsafe fn paint_images_tab(mem_dc: HDC, state: &SettingsUiState, r_card: i32, r_pill: i32) {
    let y0 = TAB_Y_OFFSET;

    // Card 1: Format & Quality
    draw_round_box(
        mem_dc,
        &state.rect(20, 66 + y0, 410, 178 + y0),
        r_card,
        rgb(23, 25, 35),
        rgb(40, 44, 62),
    );
    draw_text_str(
        mem_dc,
        "OUTPUT FORMAT & QUALITY",
        state.rect(36, 74 + y0, 300, 94 + y0),
        rgb(148, 163, 184),
        state.font_section,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_segment(
        mem_dc,
        state.rect(36, 98 + y0, 152, 130 + y0),
        "WebP",
        state.draft.format == OutputFormat::WebP,
        state.hover == HitZone::FmtWebP,
        r_pill,
        state.font_body,
    );
    draw_segment(
        mem_dc,
        state.rect(156, 98 + y0, 272, 130 + y0),
        "JPEG",
        state.draft.format == OutputFormat::Jpeg,
        state.hover == HitZone::FmtJpeg,
        r_pill,
        state.font_body,
    );
    draw_segment(
        mem_dc,
        state.rect(276, 98 + y0, 394, 130 + y0),
        "PNG",
        state.draft.format == OutputFormat::Png,
        state.hover == HitZone::FmtPng,
        r_pill,
        state.font_body,
    );

    // Quality slider
    let track = state.slider_track_rect();
    let pad = state.s(8);
    let track_l = track.left + pad;
    let track_r = track.right - pad;
    let cy = (track.top + track.bottom) / 2;
    let th = state.s(6);
    let base_track = RECT {
        left: track_l,
        top: cy - th / 2,
        right: track_r,
        bottom: cy + th / 2,
    };
    let is_png = state.draft.format == OutputFormat::Png;
    draw_round_box(mem_dc, &base_track, th, rgb(36, 40, 56), rgb(48, 53, 74));

    let ratio = ((state.draft.quality.clamp(10, 100) as f32) - 10.0) / 90.0;
    let knob_x = track_l + ((track_r - track_l) as f32 * ratio).round() as i32;
    let fill_rc = RECT {
        left: track_l,
        top: base_track.top,
        right: knob_x.max(track_l + th),
        bottom: base_track.bottom,
    };
    let accent = if is_png { rgb(71, 85, 105) } else { rgb(99, 102, 241) };
    draw_round_box(mem_dc, &fill_rc, th, accent, accent);

    let kr = state.s(7);
    let knob_color = if is_png { rgb(148, 163, 184) } else { rgb(255, 255, 255) };
    let k_pen = CreatePen(PS_SOLID, 2, accent);
    let k_brush = CreateSolidBrush(knob_color);
    let op = SelectObject(mem_dc, k_pen);
    let ob = SelectObject(mem_dc, k_brush);
    Ellipse(mem_dc, knob_x - kr, cy - kr, knob_x + kr, cy + kr);
    SelectObject(mem_dc, op);
    SelectObject(mem_dc, ob);
    DeleteObject(k_pen);
    DeleteObject(k_brush);

    let q_text = if is_png {
        "Lossless".to_string()
    } else {
        format!("{}%", state.draft.quality)
    };
    draw_text_str(
        mem_dc,
        &q_text,
        state.rect(340, 144 + y0, 396, 174 + y0),
        if is_png { rgb(148, 163, 184) } else { rgb(224, 231, 255) },
        state.font_body,
        DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
    );

    // Card 2: Auto-Downscale
    draw_round_box(
        mem_dc,
        &state.rect(20, 186 + y0, 410, 290 + y0),
        r_card,
        rgb(23, 25, 35),
        rgb(40, 44, 62),
    );
    draw_text_str(
        mem_dc,
        "AUTO-DOWNSCALE",
        state.rect(36, 192 + y0, 300, 210 + y0),
        rgb(148, 163, 184),
        state.font_section,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_segment(
        mem_dc,
        state.rect(36, 212 + y0, 152, 244 + y0),
        "Off",
        state.draft.resize_mode == ResizeMode::None,
        state.hover == HitZone::ResizeOff,
        r_pill,
        state.font_body,
    );
    draw_segment(
        mem_dc,
        state.rect(156, 212 + y0, 272, 244 + y0),
        "Scale %",
        state.draft.resize_mode == ResizeMode::Percentage,
        state.hover == HitZone::ResizePct,
        r_pill,
        state.font_body,
    );
    draw_segment(
        mem_dc,
        state.rect(276, 212 + y0, 394, 244 + y0),
        "Max px",
        state.draft.resize_mode == ResizeMode::MaxDimension,
        state.hover == HitZone::ResizeMax,
        r_pill,
        state.font_body,
    );

    if state.draft.resize_mode == ResizeMode::None {
        draw_text_str(
            mem_dc,
            "Keep original screenshot dimensions",
            state.rect(36, 254 + y0, 394, 282 + y0),
            rgb(100, 116, 139),
            state.font_sub,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
    } else {
        draw_segment(
            mem_dc,
            state.rect(36, 254 + y0, 66, 282 + y0),
            "-",
            false,
            state.hover == HitZone::StepperMinus,
            state.s(8),
            state.font_body,
        );
        let val_label = match state.draft.resize_mode {
            ResizeMode::Percentage => format!("{}%", state.draft.resize_percentage),
            ResizeMode::MaxDimension => format!("{} px", state.draft.max_dimension),
            ResizeMode::None => String::new(),
        };
        let val_rc = state.rect(70, 254 + y0, 140, 282 + y0);
        draw_round_box(mem_dc, &val_rc, state.s(8), rgb(18, 20, 28), rgb(44, 48, 66));
        draw_text_str(
            mem_dc,
            &val_label,
            val_rc,
            rgb(241, 245, 249),
            state.font_body,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        draw_segment(
            mem_dc,
            state.rect(144, 254 + y0, 174, 282 + y0),
            "+",
            false,
            state.hover == HitZone::StepperPlus,
            state.s(8),
            state.font_body,
        );

        let presets = state.resize_preset_values();
        let current_val = match state.draft.resize_mode {
            ResizeMode::Percentage => state.draft.resize_percentage as u32,
            ResizeMode::MaxDimension => state.draft.max_dimension,
            ResizeMode::None => 0,
        };
        for (i, &pv) in presets.iter().enumerate() {
            let l = 192 + (i as i32) * 68;
            let lbl = if state.draft.resize_mode == ResizeMode::Percentage {
                format!("{pv}%")
            } else {
                format!("{pv}")
            };
            draw_segment(
                mem_dc,
                state.rect(l, 254 + y0, l + 62, 282 + y0),
                &lbl,
                current_val == pv,
                state.hover == HitZone::Preset(i),
                state.s(8),
                state.font_small,
            );
        }
    }

    // Card 3: Behavior
    draw_round_box(
        mem_dc,
        &state.rect(20, 298 + y0, 410, 408 + y0),
        r_card,
        rgb(23, 25, 35),
        rgb(40, 44, 62),
    );
    let toggles = [
        (
            "Auto-optimize screenshots",
            state.rect(36, 304 + y0, 340, 332 + y0),
            state.rect(348, 304 + y0, 396, 332 + y0),
            state.draft.enabled,
            HitZone::ToggleEnabled,
        ),
        (
            "Floating corner badge",
            state.rect(36, 338 + y0, 340, 366 + y0),
            state.rect(348, 338 + y0, 396, 366 + y0),
            state.draft.show_badge,
            HitZone::ToggleBadge,
        ),
        (
            "Start with Windows",
            state.rect(36, 372 + y0, 340, 400 + y0),
            state.rect(348, 372 + y0, 396, 400 + y0),
            state.draft.start_with_windows,
            HitZone::ToggleAutostart,
        ),
    ];
    for (label, text_rc, sw_rc, on, zone) in toggles {
        draw_text_str(
            mem_dc,
            label,
            text_rc,
            rgb(226, 232, 240),
            state.font_body,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
        draw_toggle(mem_dc, sw_rc, on, state.hover == zone, state.scale);
    }
}

unsafe fn paint_text_tab(mem_dc: HDC, state: &SettingsUiState, r_card: i32, r_pill: i32) {
    // Card 1: Text -> @file Conversion
    draw_round_box(
        mem_dc,
        &state.rect(20, 104, 410, 198),
        r_card,
        rgb(23, 25, 35),
        rgb(40, 44, 62),
    );
    draw_text_str(
        mem_dc,
        "LARGE TEXT -> @FILE (ANTIGRAVITY)",
        state.rect(36, 110, 340, 128),
        rgb(148, 163, 184),
        state.font_section,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_text_str(
        mem_dc,
        "Convert huge copied text to @file",
        state.rect(36, 128, 340, 156),
        rgb(226, 232, 240),
        state.font_body,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_toggle(
        mem_dc,
        state.rect(348, 128, 396, 156),
        state.draft.text_to_file_enabled,
        state.hover == HitZone::ToggleTextEnabled,
        state.scale,
    );
    draw_text_str(
        mem_dc,
        "Auto-match Antigravity window title",
        state.rect(36, 162, 340, 190),
        rgb(226, 232, 240),
        state.font_body,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_toggle(
        mem_dc,
        state.rect(348, 162, 396, 190),
        state.draft.text_auto_match_window,
        state.hover == HitZone::ToggleAutoMatch,
        state.scale,
    );

    // Card 2: Active Project Folder
    draw_round_box(
        mem_dc,
        &state.rect(20, 206, 410, 282),
        r_card,
        rgb(23, 25, 35),
        rgb(40, 44, 62),
    );
    draw_text_str(
        mem_dc,
        "ACTIVE ANTIGRAVITY PROJECT FOLDER",
        state.rect(36, 212, 340, 230),
        rgb(148, 163, 184),
        state.font_section,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );

    let path_rc = state.rect(36, 232, 306, 264);
    draw_round_box(mem_dc, &path_rc, state.s(8), rgb(18, 20, 28), rgb(44, 48, 66));
    let (path_text, path_color) = match state.draft.active_project_dir {
        Some(ref dir) => (dir.to_string_lossy().into_owned(), rgb(226, 232, 240)),
        None => ("No project folder selected".to_string(), rgb(100, 116, 139)),
    };
    let mut padded_rc = path_rc;
    padded_rc.left += state.s(10);
    padded_rc.right -= state.s(10);
    draw_text_str(
        mem_dc,
        &path_text,
        padded_rc,
        path_color,
        state.font_small,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_PATH_ELLIPSIS,
    );
    draw_segment(
        mem_dc,
        state.rect(314, 232, 394, 264),
        "Browse...",
        false,
        state.hover == HitZone::BtnBrowseProject,
        r_pill,
        state.font_small,
    );

    // Card 3: Trigger Threshold
    draw_round_box(
        mem_dc,
        &state.rect(20, 290, 410, 404),
        r_card,
        rgb(23, 25, 35),
        rgb(40, 44, 62),
    );
    draw_text_str(
        mem_dc,
        "TRIGGER THRESHOLD (EITHER EXCEEDED)",
        state.rect(36, 296, 360, 314),
        rgb(148, 163, 184),
        state.font_section,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );

    // Min Chars row
    draw_text_str(
        mem_dc,
        "Chars:",
        state.rect(36, 316, 94, 344),
        rgb(226, 232, 240),
        state.font_body,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_segment(
        mem_dc,
        state.rect(98, 316, 126, 344),
        "-",
        false,
        state.hover == HitZone::CharsMinus,
        state.s(8),
        state.font_body,
    );
    let chars_rc = state.rect(130, 316, 190, 344);
    draw_round_box(mem_dc, &chars_rc, state.s(8), rgb(18, 20, 28), rgb(44, 48, 66));
    draw_text_str(
        mem_dc,
        &state.draft.text_min_chars.to_string(),
        chars_rc,
        rgb(241, 245, 249),
        state.font_small,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
    draw_segment(
        mem_dc,
        state.rect(194, 316, 222, 344),
        "+",
        false,
        state.hover == HitZone::CharsPlus,
        state.s(8),
        state.font_body,
    );
    for (i, &cv) in SettingsUiState::char_presets().iter().enumerate() {
        let l = 234 + (i as i32) * 54;
        draw_segment(
            mem_dc,
            state.rect(l, 316, l + 50, 344),
            &cv.to_string(),
            state.draft.text_min_chars == cv,
            state.hover == HitZone::CharsPreset(i),
            state.s(8),
            state.font_small,
        );
    }

    // Min Lines row
    draw_text_str(
        mem_dc,
        "Lines:",
        state.rect(36, 360, 94, 388),
        rgb(226, 232, 240),
        state.font_body,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_segment(
        mem_dc,
        state.rect(98, 360, 126, 388),
        "-",
        false,
        state.hover == HitZone::LinesMinus,
        state.s(8),
        state.font_body,
    );
    let lines_rc = state.rect(130, 360, 190, 388);
    draw_round_box(mem_dc, &lines_rc, state.s(8), rgb(18, 20, 28), rgb(44, 48, 66));
    draw_text_str(
        mem_dc,
        &state.draft.text_min_lines.to_string(),
        lines_rc,
        rgb(241, 245, 249),
        state.font_small,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
    draw_segment(
        mem_dc,
        state.rect(194, 360, 222, 388),
        "+",
        false,
        state.hover == HitZone::LinesPlus,
        state.s(8),
        state.font_body,
    );
    for (i, &lv) in SettingsUiState::line_presets().iter().enumerate() {
        let l = 234 + (i as i32) * 54;
        draw_segment(
            mem_dc,
            state.rect(l, 360, l + 50, 388),
            &lv.to_string(),
            state.draft.text_min_lines == lv,
            state.hover == HitZone::LinesPreset(i),
            state.s(8),
            state.font_small,
        );
    }

    draw_text_str(
        mem_dc,
        "Saved to <project>\\.clipoxide\\clip_<ts>.txt (last 20 kept)",
        state.rect(24, 412, 408, 434),
        rgb(100, 116, 139),
        state.font_small,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
}

unsafe fn paint_settings(hwnd: HWND, hdc: HDC, state: &SettingsUiState) {
    let mut client = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    GetClientRect(hwnd, &mut client);
    let w = client.right - client.left;
    let h = client.bottom - client.top;

    let mem_dc = CreateCompatibleDC(hdc);
    let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
    let old_bmp = SelectObject(mem_dc, mem_bmp);

    let bg = CreateSolidBrush(rgb(16, 17, 24));
    FillRect(mem_dc, &client, bg);
    DeleteObject(bg);
    SetBkMode(mem_dc, TRANSPARENT as i32);

    let r_card = state.s(14);
    let r_pill = state.s(10);

    // Header
    draw_text_str(
        mem_dc,
        "ClipOxide",
        state.rect(22, 12, 240, 38),
        rgb(248, 250, 252),
        state.font_title,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_text_str(
        mem_dc,
        "Zero-overhead clipboard optimizer",
        state.rect(22, 37, 320, 56),
        rgb(148, 163, 184),
        state.font_sub,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    let ver_rc = state.rect(354, 17, 410, 39);
    draw_round_box(mem_dc, &ver_rc, r_pill, rgb(28, 31, 48), rgb(55, 62, 92));
    draw_text_str(
        mem_dc,
        "v0.2",
        ver_rc,
        rgb(165, 180, 252),
        state.font_small,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );

    // Tab Switcher
    draw_segment(
        mem_dc,
        state.rect(20, 64, 211, 94),
        "Images",
        state.tab == SettingsTab::Images,
        state.hover == HitZone::TabImages,
        r_pill,
        state.font_body,
    );
    draw_segment(
        mem_dc,
        state.rect(219, 64, 410, 94),
        "Text -> @file",
        state.tab == SettingsTab::TextToFile,
        state.hover == HitZone::TabText,
        r_pill,
        state.font_body,
    );

    match state.tab {
        SettingsTab::Images => paint_images_tab(mem_dc, state, r_card, r_pill),
        SettingsTab::TextToFile => paint_text_tab(mem_dc, state, r_card, r_pill),
    }

    // Footer buttons
    draw_segment(
        mem_dc,
        state.rect(20, 458, 142, 492),
        "Output Folder",
        false,
        state.hover == HitZone::BtnFolder,
        r_pill,
        state.font_body,
    );
    draw_segment(
        mem_dc,
        state.rect(240, 458, 320, 492),
        "Cancel",
        false,
        state.hover == HitZone::BtnCancel,
        r_pill,
        state.font_body,
    );
    let save_rc = state.rect(330, 458, 410, 492);
    let save_fill = if state.hover == HitZone::BtnSave {
        rgb(115, 118, 247)
    } else {
        rgb(99, 102, 241)
    };
    draw_round_box(mem_dc, &save_rc, r_pill, save_fill, rgb(129, 140, 248));
    draw_text_str(
        mem_dc,
        "Save",
        save_rc,
        rgb(255, 255, 255),
        state.font_body,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );

    BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
    SelectObject(mem_dc, old_bmp);
    DeleteObject(mem_bmp);
    DeleteDC(mem_dc);
}

unsafe extern "system" fn settings_wnd_proc(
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
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsUiState;
            if !ptr.is_null() {
                let s = &mut *ptr;
                s.font_title = make_font(s.scale, 20, 700);
                s.font_sub = make_font(s.scale, 12, 400);
                s.font_section = make_font(s.scale, 11, 700);
                s.font_body = make_font(s.scale, 13, 500);
                s.font_small = make_font(s.scale, 12, 600);
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_MOUSEMOVE => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsUiState;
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
                if state.dragging_slider {
                    state.update_slider_from_x(x);
                    InvalidateRect(hwnd, null(), 0);
                } else {
                    let hit = state.hit_test(x, y);
                    if hit != state.hover {
                        state.hover = hit;
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
            }
            0
        }
        WM_MOUSELEAVE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsUiState;
            if !ptr.is_null() {
                let state = &mut *ptr;
                state.tracking_leave = false;
                if state.hover != HitZone::None {
                    state.hover = HitZone::None;
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        WM_SETCURSOR => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsUiState;
            if !ptr.is_null() && (*ptr).hover != HitZone::None {
                SetCursor(LoadCursorW(null_mut(), IDC_HAND));
                return 1;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsUiState;
            if !ptr.is_null() {
                let state = &mut *ptr;
                let hit = state.hit_test(x, y);
                match hit {
                    HitZone::TabImages => {
                        state.tab = SettingsTab::Images;
                        state.hover = HitZone::None;
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::TabText => {
                        state.tab = SettingsTab::TextToFile;
                        state.hover = HitZone::None;
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::Slider => {
                        state.dragging_slider = true;
                        SetCapture(hwnd);
                        state.update_slider_from_x(x);
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::FmtWebP => {
                        state.draft.format = OutputFormat::WebP;
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::FmtJpeg => {
                        state.draft.format = OutputFormat::Jpeg;
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::FmtPng => {
                        state.draft.format = OutputFormat::Png;
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::ResizeOff => {
                        state.draft.resize_mode = ResizeMode::None;
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::ResizePct => {
                        state.draft.resize_mode = ResizeMode::Percentage;
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::ResizeMax => {
                        state.draft.resize_mode = ResizeMode::MaxDimension;
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::StepperMinus => {
                        match state.draft.resize_mode {
                            ResizeMode::Percentage => {
                                state.draft.resize_percentage =
                                    state.draft.resize_percentage.saturating_sub(5).clamp(10, 99);
                            }
                            ResizeMode::MaxDimension => {
                                state.draft.max_dimension =
                                    state.draft.max_dimension.saturating_sub(128).clamp(128, 8192);
                            }
                            ResizeMode::None => {}
                        }
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::StepperPlus => {
                        match state.draft.resize_mode {
                            ResizeMode::Percentage => {
                                state.draft.resize_percentage =
                                    state.draft.resize_percentage.saturating_add(5).clamp(10, 99);
                            }
                            ResizeMode::MaxDimension => {
                                state.draft.max_dimension =
                                    state.draft.max_dimension.saturating_add(128).clamp(128, 8192);
                            }
                            ResizeMode::None => {}
                        }
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::Preset(i) => {
                        let pv = state.resize_preset_values()[i];
                        match state.draft.resize_mode {
                            ResizeMode::Percentage => state.draft.resize_percentage = pv as u8,
                            ResizeMode::MaxDimension => state.draft.max_dimension = pv,
                            ResizeMode::None => {}
                        }
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::ToggleEnabled => {
                        state.draft.enabled = !state.draft.enabled;
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::ToggleBadge => {
                        state.draft.show_badge = !state.draft.show_badge;
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::ToggleAutostart => {
                        state.draft.start_with_windows = !state.draft.start_with_windows;
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::ToggleTextEnabled => {
                        state.draft.text_to_file_enabled = !state.draft.text_to_file_enabled;
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::ToggleAutoMatch => {
                        state.draft.text_auto_match_window = !state.draft.text_auto_match_window;
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::BtnBrowseProject => {
                        if let Some(dir) = text_handler::pick_folder_dialog(
                            hwnd,
                            "Select Antigravity Project Folder",
                        ) {
                            state.draft.set_active_project_dir(dir);
                            InvalidateRect(hwnd, null(), 0);
                        }
                    }
                    HitZone::CharsMinus => {
                        state.draft.text_min_chars =
                            state.draft.text_min_chars.saturating_sub(250).clamp(100, 100_000);
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::CharsPlus => {
                        state.draft.text_min_chars =
                            state.draft.text_min_chars.saturating_add(250).clamp(100, 100_000);
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::CharsPreset(i) => {
                        state.draft.text_min_chars = SettingsUiState::char_presets()[i];
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::LinesMinus => {
                        state.draft.text_min_lines =
                            state.draft.text_min_lines.saturating_sub(5).clamp(5, 5_000);
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::LinesPlus => {
                        state.draft.text_min_lines =
                            state.draft.text_min_lines.saturating_add(5).clamp(5, 5_000);
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::LinesPreset(i) => {
                        state.draft.text_min_lines = SettingsUiState::line_presets()[i];
                        InvalidateRect(hwnd, null(), 0);
                    }
                    HitZone::BtnFolder => {
                        clipboard::open_output_folder();
                    }
                    HitZone::BtnCancel => {
                        DestroyWindow(hwnd);
                    }
                    HitZone::BtnSave => {
                        let clean = state.draft.clone().sanitized();
                        let _ = clean.save();
                        let _ = sync_autostart(clean.start_with_windows);
                        *state.shared_config.lock().unwrap() = clean;
                        PostMessageW(state.main_hwnd, WM_APP_CONFIG_UPDATED, 0, 0);
                        DestroyWindow(hwnd);
                    }
                    HitZone::None => {}
                }
            }
            0
        }
        WM_LBUTTONUP => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsUiState;
            if !ptr.is_null() && (*ptr).dragging_slider {
                (*ptr).dragging_slider = false;
                ReleaseCapture();
            }
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsUiState;
            if !ptr.is_null() && !hdc.is_null() {
                paint_settings(hwnd, hdc, &*ptr);
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_DESTROY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsUiState;
            if !ptr.is_null() {
                if let Ok(mut slot) = (*ptr).active_hwnd_slot.lock() {
                    *slot = None;
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
            trim_working_set();
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
