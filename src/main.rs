#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod badge;
mod clipboard;
mod config;
mod dib;
mod optimizer;
mod settings_ui;
mod text_handler;
mod tray;

use badge::CornerBadge;
use clipboard::{
    read_clipboard_image, read_clipboard_text, restore_backup_to_clipboard,
    write_optimized_to_clipboard, write_text_to_clipboard, ClipboardBackup,
};
use config::Config;
use optimizer::{format_bytes, optimize_image, InputImage, OptimizationOutcome};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use tray::{TrayAction, TrayController};
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, GetClipboardSequenceNumber, RemoveClipboardFormatListener,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentProcess};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetWindowLongPtrW,
    PostMessageW, PostQuitMessage, RegisterClassW, SetProcessDPIAware, SetWindowLongPtrW,
    TranslateMessage, CREATESTRUCTW, GWLP_USERDATA, HWND_MESSAGE, MSG, WM_CLIPBOARDUPDATE,
    WM_DESTROY, WM_NCCREATE, WNDCLASSW,
};

pub const WM_APP_OPT_DONE: u32 = 0x8001;
pub const WM_APP_RESTORE_ORIGINAL: u32 = 0x8002;
pub const WM_APP_TRAY_EVENT: u32 = 0x8003;
pub const WM_APP_CONFIG_UPDATED: u32 = 0x8004;

pub fn trim_working_set() {
    unsafe {
        K32EmptyWorkingSet(GetCurrentProcess());
    }
}

struct WorkerJob {
    seq: u32,
    image: InputImage,
    backup: ClipboardBackup,
    config: Config,
}

struct WorkerResult {
    seq: u32,
    backup: ClipboardBackup,
    outcome: Result<OptimizationOutcome, String>,
}

struct AppState {
    hwnd: HWND,
    shared_config: Arc<Mutex<Config>>,
    job_tx: Sender<WorkerJob>,
    latest_result: Arc<Mutex<Option<WorkerResult>>>,
    last_written_seq: u32,
    ignore_clipboard_until: Option<std::time::Instant>,
    last_backup: Option<ClipboardBackup>,
    badge: Option<CornerBadge>,
    tray: Option<TrayController>,
    settings_hwnd: Arc<Mutex<Option<isize>>>,
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn spawn_worker(
    main_hwnd: HWND,
    rx: Receiver<WorkerJob>,
    latest_result: Arc<Mutex<Option<WorkerResult>>>,
) {
    let hwnd_raw = main_hwnd as isize;
    std::thread::spawn(move || {
        while let Ok(mut job) = rx.recv() {
            // Coalesce rapid consecutive screenshots: keep only the newest queued job.
            while let Ok(newer) = rx.try_recv() {
                job = newer;
            }
            let outcome = optimize_image(&job.image, &job.config);
            drop(job.image);
            if let Ok(mut slot) = latest_result.lock() {
                *slot = Some(WorkerResult {
                    seq: job.seq,
                    backup: job.backup,
                    outcome,
                });
            }
            unsafe {
                PostMessageW(hwnd_raw as HWND, WM_APP_OPT_DONE, 0, 0);
            }
        }
    });
}

fn handle_clipboard_update(state: &mut AppState) {
    if let Some(until) = state.ignore_clipboard_until {
        if std::time::Instant::now() < until {
            return;
        }
        state.ignore_clipboard_until = None;
    }
    let cfg = state.shared_config.lock().unwrap().clone();
    let current_seq = unsafe { GetClipboardSequenceNumber() };
    if state.last_written_seq != 0 && current_seq == state.last_written_seq {
        return;
    }

    if cfg.enabled {
        if let Some(snapshot) = read_clipboard_image(state.hwnd) {
            if state.last_written_seq != 0 && snapshot.seq == state.last_written_seq {
                return;
            }
            let _ = state.job_tx.send(WorkerJob {
                seq: snapshot.seq,
                image: snapshot.image,
                backup: snapshot.backup,
                config: cfg,
            });
            return;
        }
    }

    if cfg.text_to_file_enabled {
        if let Some((text, seq)) = read_clipboard_text(state.hwnd) {
            if state.last_written_seq != 0 && seq == state.last_written_seq {
                return;
            }
            if !text_handler::should_convert_text(&text, &cfg) {
                return;
            }
            let Some(project_dir) = text_handler::resolve_target_project_dir(&cfg) else {
                if cfg.show_badge {
                    if let Some(ref badge) = state.badge {
                        badge.show(
                            "Text -> @file · No project set",
                            "Select a folder in Tray or Settings",
                            None,
                            false,
                        );
                    }
                }
                return;
            };

            let backup = ClipboardBackup::save_text_to_disk(&text);
            if let Ok(saved) = text_handler::save_text_to_project(&text, &project_dir) {
                if let Ok(new_seq) = write_text_to_clipboard(state.hwnd, &saved.mention_text) {
                    state.last_written_seq = new_seq;
                    state.last_backup = Some(backup);
                    if let Some(ref tray) = state.tray {
                        tray.sync_state(&cfg, true);
                    }
                    if cfg.show_badge {
                        if let Some(ref badge) = state.badge {
                            let proj_name = project_dir
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("project");
                            let title = format!("Text -> @file · {proj_name}");
                            let detail = format!(
                                "{} lines ({})",
                                saved.line_count,
                                format_bytes(saved.byte_size)
                            );
                            badge.show(&title, &detail, Some("@file"), true);
                        }
                    }
                    trim_working_set();
                }
            }
        }
    }
}

fn handle_optimization_done(state: &mut AppState) {
    let result = match state.latest_result.lock() {
        Ok(mut slot) => slot.take(),
        Err(_) => None,
    };
    let Some(res) = result else {
        return;
    };

    let current_seq = unsafe { GetClipboardSequenceNumber() };
    if current_seq != res.seq {
        return;
    }

    let cfg = state.shared_config.lock().unwrap().clone();
    match res.outcome {
        Ok(OptimizationOutcome::Optimized {
            bytes,
            format,
            alpha_fallback,
            original_size,
            optimized_size,
            width,
            height,
        }) => {
            if let Ok((_, new_seq)) = write_optimized_to_clipboard(state.hwnd, &bytes, format) {
                state.last_written_seq = new_seq;
                state.last_backup = Some(res.backup);
                if let Some(ref tray) = state.tray {
                    tray.sync_state(&cfg, true);
                }

                if cfg.show_badge {
                    if let Some(ref badge) = state.badge {
                        let fmt_label = if alpha_fallback {
                            "PNG (alpha)".to_string()
                        } else {
                            format.label().to_string()
                        };
                        let pct = if original_size > 0 && optimized_size <= original_size {
                            (((original_size - optimized_size) as f64 / original_size as f64)
                                * 100.0)
                                .round() as i64
                        } else if original_size > 0 {
                            -(((optimized_size - original_size) as f64 / original_size as f64)
                                * 100.0)
                                .round() as i64
                        } else {
                            0
                        };
                        let sign_str = if pct >= 0 {
                            format!("-{pct}%")
                        } else {
                            format!("+{}%", -pct)
                        };
                        let title = format!("{fmt_label} · {width}×{height}");
                        let detail = format!(
                            "{} -> {}",
                            format_bytes(original_size),
                            format_bytes(optimized_size)
                        );
                        badge.show(&title, &detail, Some(&sign_str), true);
                    }
                }
            }
        }
        Ok(OptimizationOutcome::AlreadyOptimal { original_size }) => {
            if cfg.show_badge {
                if let Some(ref badge) = state.badge {
                    badge.show(
                        "Already optimal",
                        &format!("Kept original ({})", format_bytes(original_size)),
                        None,
                        false,
                    );
                }
            }
        }
        Ok(OptimizationOutcome::SkippedTooSmall) | Err(_) => {}
    }

    trim_working_set();
}

fn handle_restore_original(state: &mut AppState) {
    let Some(ref backup) = state.last_backup else {
        return;
    };
    if let Ok(new_seq) = restore_backup_to_clipboard(state.hwnd, backup) {
        state.last_written_seq = new_seq;
        state.ignore_clipboard_until =
            Some(std::time::Instant::now() + std::time::Duration::from_millis(800));
        state.last_backup = None;
        let cfg = state.shared_config.lock().unwrap().clone();
        if let Some(ref tray) = state.tray {
            tray.sync_state(&cfg, false);
        }
        if cfg.show_badge {
            if let Some(ref badge) = state.badge {
                badge.show(
                    "Restored",
                    "Original clipboard content restored",
                    None,
                    false,
                );
            }
        }
    }
    trim_working_set();
}

fn handle_tray_actions(state: &mut AppState) {
    let actions = match state.tray {
        Some(ref tray) => tray.drain_actions(),
        None => return,
    };

    for action in actions {
        match action {
            TrayAction::ToggleEnabled => {
                let mut cfg = state.shared_config.lock().unwrap();
                cfg.enabled = !cfg.enabled;
                let _ = cfg.save();
                let snapshot = cfg.clone();
                drop(cfg);
                if let Some(ref tray) = state.tray {
                    tray.sync_state(&snapshot, state.last_backup.is_some());
                }
            }
            TrayAction::ToggleTextToFile => {
                let mut cfg = state.shared_config.lock().unwrap();
                cfg.text_to_file_enabled = !cfg.text_to_file_enabled;
                let _ = cfg.save();
                let snapshot = cfg.clone();
                drop(cfg);
                if let Some(ref tray) = state.tray {
                    tray.sync_state(&snapshot, state.last_backup.is_some());
                }
            }
            TrayAction::RestoreOriginal => {
                handle_restore_original(state);
            }
            TrayAction::SelectFormat(fmt) => {
                let mut cfg = state.shared_config.lock().unwrap();
                cfg.format = fmt;
                let _ = cfg.save();
                let snapshot = cfg.clone();
                drop(cfg);
                if let Some(ref tray) = state.tray {
                    tray.sync_state(&snapshot, state.last_backup.is_some());
                }
            }
            TrayAction::PickProjectFolder => {
                if let Some(dir) = text_handler::pick_folder_dialog(
                    state.hwnd,
                    "Select Antigravity Project Folder",
                ) {
                    let mut cfg = state.shared_config.lock().unwrap();
                    cfg.set_active_project_dir(dir);
                    let _ = cfg.save();
                    let snapshot = cfg.clone();
                    drop(cfg);
                    if let Some(ref tray) = state.tray {
                        tray.sync_state(&snapshot, state.last_backup.is_some());
                    }
                }
                trim_working_set();
            }
            TrayAction::SelectRecentProject(idx) => {
                let mut cfg = state.shared_config.lock().unwrap();
                if let Some(dir) = cfg.recent_project_dirs.get(idx).cloned() {
                    cfg.set_active_project_dir(dir);
                    let _ = cfg.save();
                }
                let snapshot = cfg.clone();
                drop(cfg);
                if let Some(ref tray) = state.tray {
                    tray.sync_state(&snapshot, state.last_backup.is_some());
                }
            }
            TrayAction::OpenOutputFolder => {
                clipboard::open_output_folder();
            }
            TrayAction::OpenSettings => {
                settings_ui::open_settings_window(
                    state.hwnd,
                    Arc::clone(&state.shared_config),
                    Arc::clone(&state.settings_hwnd),
                );
            }
            TrayAction::Quit => unsafe {
                if let Some(ref badge) = state.badge {
                    badge.hide();
                }
                PostQuitMessage(0);
            },
        }
    }
}

unsafe extern "system" fn main_wnd_proc(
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
        WM_CLIPBOARDUPDATE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                handle_clipboard_update(&mut *ptr);
            }
            0
        }
        WM_APP_OPT_DONE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                handle_optimization_done(&mut *ptr);
            }
            0
        }
        WM_APP_RESTORE_ORIGINAL => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                handle_restore_original(&mut *ptr);
            }
            0
        }
        WM_APP_TRAY_EVENT => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                handle_tray_actions(&mut *ptr);
            }
            0
        }
        WM_APP_CONFIG_UPDATED => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
            if !ptr.is_null() {
                let state = &*ptr;
                let cfg = state.shared_config.lock().unwrap().clone();
                if let Some(ref tray) = state.tray {
                    tray.sync_state(&cfg, state.last_backup.is_some());
                }
            }
            0
        }
        WM_DESTROY => {
            RemoveClipboardFormatListener(hwnd);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn main() {
    unsafe {
        SetProcessDPIAware();
    }

    let mutex_name = to_wide_null("Local\\ClipOxide_SingleInstance_Mutex");
    let _instance_mutex = unsafe { CreateMutexW(null(), 1, mutex_name.as_ptr()) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return;
    }

    let cfg = Config::load();
    let shared_config = Arc::new(Mutex::new(cfg.clone()));
    let latest_result = Arc::new(Mutex::new(None));
    let (job_tx, job_rx) = mpsc::channel::<WorkerJob>();

    let hinstance = unsafe { GetModuleHandleW(null()) };
    let class_name = to_wide_null("ClipOxideMessageWindow");
    let wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(main_wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: null_mut(),
        hCursor: null_mut(),
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class_name.as_ptr(),
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let mut state = Box::new(AppState {
        hwnd: null_mut(),
        shared_config: Arc::clone(&shared_config),
        job_tx,
        latest_result: Arc::clone(&latest_result),
        last_written_seq: 0,
        ignore_clipboard_until: None,
        last_backup: None,
        badge: None,
        tray: None,
        settings_hwnd: Arc::new(Mutex::new(None)),
    });
    let state_ptr = &mut *state as *mut AppState;

    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            hinstance,
            state_ptr as *const core::ffi::c_void,
        )
    };
    if hwnd.is_null() {
        return;
    }
    state.hwnd = hwnd;

    state.badge = CornerBadge::new(hwnd).ok();
    state.tray = TrayController::new(hwnd, &cfg).ok();

    spawn_worker(hwnd, job_rx, latest_result);

    unsafe {
        AddClipboardFormatListener(hwnd);
    }

    // Trim initial startup pages before entering the idle message loop.
    trim_working_set();

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let ret = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
        if ret <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
