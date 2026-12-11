use crate::config::OutputFormat;
use crate::dib;
use crate::optimizer::{InputImage, InputSourceFormat};
use image::ImageFormat;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{GlobalFree, BOOL, HWND, POINT};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
use windows_sys::Win32::UI::Shell::{ShellExecuteW, DROPFILES};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;
const MAX_TEMP_FILES: usize = 10;

/// Disk-backed undo snapshot stored under `%TEMP%\ClipOxide\_backup` so large 4K bitmaps
/// or huge copied text do not stay resident in RAM while ClipOxide idles.
#[derive(Debug, Clone)]
pub struct ClipboardBackup {
    pub png_path: Option<PathBuf>,
    pub dibv5_path: Option<PathBuf>,
    pub dib_path: Option<PathBuf>,
    pub text_path: Option<PathBuf>,
}

impl ClipboardBackup {
    fn backup_dir() -> PathBuf {
        output_dir().join("_backup")
    }

    pub fn save_to_disk(
        png: Option<&[u8]>,
        dibv5: Option<&[u8]>,
        dib: Option<&[u8]>,
    ) -> Self {
        let dir = Self::backup_dir();
        let _ = fs::create_dir_all(&dir);
        let _ = fs::remove_file(dir.join("last.txt"));

        let write_slot = |name: &str, data: Option<&[u8]>| -> Option<PathBuf> {
            let p = dir.join(name);
            match data {
                Some(bytes) if !bytes.is_empty() && fs::write(&p, bytes).is_ok() => Some(p),
                _ => {
                    let _ = fs::remove_file(&p);
                    None
                }
            }
        };

        Self {
            png_path: write_slot("last.png", png),
            dibv5_path: write_slot("last.dibv5", dibv5),
            dib_path: write_slot("last.dib", dib),
            text_path: None,
        }
    }

    pub fn save_text_to_disk(text: &str) -> Self {
        let dir = Self::backup_dir();
        let _ = fs::create_dir_all(&dir);
        for old in ["last.png", "last.dibv5", "last.dib"] {
            let _ = fs::remove_file(dir.join(old));
        }
        let p = dir.join("last.txt");
        let text_path = if fs::write(&p, text.as_bytes()).is_ok() {
            Some(p)
        } else {
            None
        };
        Self {
            png_path: None,
            dibv5_path: None,
            dib_path: None,
            text_path,
        }
    }

    pub fn clear_files(&self) {
        for p in [
            &self.png_path,
            &self.dibv5_path,
            &self.dib_path,
            &self.text_path,
        ]
        .into_iter()
        .flatten()
        {
            let _ = fs::remove_file(p);
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClipboardSnapshot {
    pub image: InputImage,
    pub backup: ClipboardBackup,
    pub seq: u32,
}

struct ClipboardGuard;

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

fn open_clipboard_with_retry(hwnd: HWND) -> Result<ClipboardGuard, String> {
    for attempt in 0..10 {
        if unsafe { OpenClipboard(hwnd) } != 0 {
            return Ok(ClipboardGuard);
        }
        if attempt < 9 {
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    Err("Failed to open Windows clipboard after retries".to_string())
}

fn is_clipboard_excluded() -> bool {
    let name: Vec<u16> = "ExcludeClipboardContentFromMonitorProcessing"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let fmt = RegisterClipboardFormatW(name.as_ptr());
        fmt != 0 && IsClipboardFormatAvailable(fmt) != 0
    }
}

fn png_clipboard_format() -> u32 {
    let name: Vec<u16> = "PNG".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { RegisterClipboardFormatW(name.as_ptr()) }
}

unsafe fn read_format_bytes(format: u32) -> Option<Vec<u8>> {
    if format == 0 || IsClipboardFormatAvailable(format) == 0 {
        return None;
    }
    let handle = GetClipboardData(format);
    if handle.is_null() {
        return None;
    }
    let size = GlobalSize(handle);
    if size == 0 {
        return None;
    }
    let ptr = GlobalLock(handle) as *const u8;
    if ptr.is_null() {
        return None;
    }
    let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
    GlobalUnlock(handle);
    Some(bytes)
}

unsafe fn alloc_global_bytes(bytes: &[u8]) -> Result<*mut core::ffi::c_void, String> {
    let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
    if hmem.is_null() {
        return Err("GlobalAlloc failed".to_string());
    }
    let ptr = GlobalLock(hmem) as *mut u8;
    if ptr.is_null() {
        GlobalFree(hmem);
        return Err("GlobalLock failed".to_string());
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
    GlobalUnlock(hmem);
    Ok(hmem)
}

unsafe fn alloc_hdrop(path: &Path) -> Result<*mut core::ffi::c_void, String> {
    let path_str = path.to_string_lossy();
    let wide: Vec<u16> = path_str
        .encode_utf16()
        .chain(std::iter::once(0))
        .chain(std::iter::once(0))
        .collect();
    let header_size = std::mem::size_of::<DROPFILES>();
    let total_bytes = header_size + wide.len() * std::mem::size_of::<u16>();

    let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_bytes);
    if hmem.is_null() {
        return Err("GlobalAlloc for CF_HDROP failed".to_string());
    }
    let ptr = GlobalLock(hmem) as *mut u8;
    if ptr.is_null() {
        GlobalFree(hmem);
        return Err("GlobalLock for CF_HDROP failed".to_string());
    }

    let dropfiles = DROPFILES {
        pFiles: header_size as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: 0 as BOOL,
        fWide: 1 as BOOL,
    };
    std::ptr::write_unaligned(ptr as *mut DROPFILES, dropfiles);
    std::ptr::copy_nonoverlapping(
        wide.as_ptr() as *const u8,
        ptr.add(header_size),
        wide.len() * std::mem::size_of::<u16>(),
    );
    GlobalUnlock(hmem);
    Ok(hmem)
}

pub fn read_clipboard_image(hwnd: HWND) -> Option<ClipboardSnapshot> {
    let _guard = open_clipboard_with_retry(hwnd).ok()?;

    // Respect password managers & sensitive clipboard markers, and ignore Explorer file copies.
    if is_clipboard_excluded() || unsafe { IsClipboardFormatAvailable(CF_HDROP) } != 0 {
        return None;
    }

    let cf_png = png_clipboard_format();
    let (png_bytes, dibv5_bytes, dib_bytes) = unsafe {
        (
            read_format_bytes(cf_png),
            read_format_bytes(CF_DIBV5),
            read_format_bytes(CF_DIB),
        )
    };
    let seq = unsafe { GetClipboardSequenceNumber() };

    let input_image = if let Some(ref png) = png_bytes {
        let dyn_img = image::load_from_memory_with_format(png, ImageFormat::Png).ok()?;
        let rgba_img = dyn_img.to_rgba8();
        let (width, height) = rgba_img.dimensions();
        InputImage {
            width,
            height,
            rgba: rgba_img.into_raw(),
            original_size: png.len(),
            source_format: InputSourceFormat::Png,
        }
    } else if let Some(ref dibv5) = dibv5_bytes {
        let decoded = dib::decode_dib(dibv5).ok()?;
        InputImage {
            width: decoded.width,
            height: decoded.height,
            rgba: decoded.rgba,
            original_size: dibv5.len(),
            source_format: InputSourceFormat::Dib,
        }
    } else if let Some(ref dib) = dib_bytes {
        let decoded = dib::decode_dib(dib).ok()?;
        InputImage {
            width: decoded.width,
            height: decoded.height,
            rgba: decoded.rgba,
            original_size: dib.len(),
            source_format: InputSourceFormat::Dib,
        }
    } else {
        return None;
    };

    let backup = ClipboardBackup::save_to_disk(
        png_bytes.as_deref(),
        dibv5_bytes.as_deref(),
        dib_bytes.as_deref(),
    );

    Some(ClipboardSnapshot {
        image: input_image,
        backup,
        seq,
    })
}

pub fn read_clipboard_text(hwnd: HWND) -> Option<(String, u32)> {
    let _guard = open_clipboard_with_retry(hwnd).ok()?;

    if is_clipboard_excluded() {
        return None;
    }

    // Never treat copied files or images as text
    let cf_png = png_clipboard_format();
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP) != 0
            || IsClipboardFormatAvailable(CF_DIBV5) != 0
            || IsClipboardFormatAvailable(CF_DIB) != 0
            || (cf_png != 0 && IsClipboardFormatAvailable(cf_png) != 0)
            || IsClipboardFormatAvailable(CF_UNICODETEXT) == 0
        {
            return None;
        }
    }

    let raw = unsafe { read_format_bytes(CF_UNICODETEXT) }?;
    let seq = unsafe { GetClipboardSequenceNumber() };

    let mut u16_units = Vec::with_capacity(raw.len() / 2);
    for &chunk in raw.as_chunks::<2>().0 {
        let unit = u16::from_le_bytes(chunk);
        if unit == 0 {
            break;
        }
        u16_units.push(unit);
    }
    let text = String::from_utf16_lossy(&u16_units);
    Some((text, seq))
}

unsafe fn alloc_unicode_text(text: &str) -> Result<*mut core::ffi::c_void, String> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
    if hmem.is_null() {
        return Err("GlobalAlloc for CF_UNICODETEXT failed".to_string());
    }
    let ptr = GlobalLock(hmem) as *mut u8;
    if ptr.is_null() {
        GlobalFree(hmem);
        return Err("GlobalLock for CF_UNICODETEXT failed".to_string());
    }
    std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr, byte_len);
    GlobalUnlock(hmem);
    Ok(hmem)
}

pub fn write_text_to_clipboard(hwnd: HWND, text: &str) -> Result<u32, String> {
    let _guard = open_clipboard_with_retry(hwnd)?;
    if unsafe { EmptyClipboard() } == 0 {
        return Err("EmptyClipboard failed".to_string());
    }
    unsafe {
        let hmem = alloc_unicode_text(text)?;
        if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
            GlobalFree(hmem);
            return Err("SetClipboardData(CF_UNICODETEXT) failed".to_string());
        }
    }
    Ok(unsafe { GetClipboardSequenceNumber() })
}

pub fn output_dir() -> PathBuf {
    std::env::temp_dir().join("ClipOxide")
}

pub fn open_output_folder() {
    let dir = output_dir();
    let _ = fs::create_dir_all(&dir);
    let verb: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    let path: Vec<u16> = dir
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn prune_old_temp_files(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            Some((modified, path))
        })
        .collect();

    if files.len() <= keep {
        return;
    }
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, path) in files.into_iter().skip(keep) {
        let _ = fs::remove_file(path);
    }
}

fn write_temp_image(bytes: &[u8], format: OutputFormat) -> Result<PathBuf, String> {
    let dir = output_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create temp dir: {e}"))?;

    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let filename = format!("clipoxide_{millis}.{}", format.extension());
    let path = dir.join(filename);
    fs::write(&path, bytes).map_err(|e| format!("Failed to write temp image: {e}"))?;
    prune_old_temp_files(&dir, MAX_TEMP_FILES);
    Ok(path)
}

pub fn write_optimized_to_clipboard(
    hwnd: HWND,
    bytes: &[u8],
    format: OutputFormat,
) -> Result<(PathBuf, u32), String> {
    let temp_path = write_temp_image(bytes, format)?;
    let _guard = open_clipboard_with_retry(hwnd)?;

    if unsafe { EmptyClipboard() } == 0 {
        return Err("EmptyClipboard failed".to_string());
    }

    unsafe {
        let hdrop = alloc_hdrop(&temp_path)?;
        if SetClipboardData(CF_HDROP, hdrop).is_null() {
            GlobalFree(hdrop);
            return Err("SetClipboardData(CF_HDROP) failed".to_string());
        }

        if format == OutputFormat::Png {
            let cf_png = png_clipboard_format();
            if cf_png != 0 {
                let hpng = alloc_global_bytes(bytes)?;
                if SetClipboardData(cf_png, hpng).is_null() {
                    GlobalFree(hpng);
                    return Err("SetClipboardData(PNG) failed".to_string());
                }
            }
        }
    }

    let seq = unsafe { GetClipboardSequenceNumber() };
    Ok((temp_path, seq))
}

pub fn restore_backup_to_clipboard(hwnd: HWND, backup: &ClipboardBackup) -> Result<u32, String> {
    let png_bytes = backup
        .png_path
        .as_ref()
        .and_then(|p| fs::read(p).ok());
    let dibv5_bytes = backup
        .dibv5_path
        .as_ref()
        .and_then(|p| fs::read(p).ok());
    let dib_bytes = backup
        .dib_path
        .as_ref()
        .and_then(|p| fs::read(p).ok());
    let text_str = backup
        .text_path
        .as_ref()
        .and_then(|p| fs::read_to_string(p).ok());

    let _guard = open_clipboard_with_retry(hwnd)?;
    if unsafe { EmptyClipboard() } == 0 {
        return Err("EmptyClipboard failed during restore".to_string());
    }

    let mut restored_any = false;
    unsafe {
        if let Some(ref txt) = text_str {
            let hmem = alloc_unicode_text(txt)?;
            if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
                GlobalFree(hmem);
            } else {
                restored_any = true;
            }
        }
        if let Some(ref png) = png_bytes {
            let cf_png = png_clipboard_format();
            if cf_png != 0 {
                let hmem = alloc_global_bytes(png)?;
                if SetClipboardData(cf_png, hmem).is_null() {
                    GlobalFree(hmem);
                } else {
                    restored_any = true;
                }
            }
        }
        if let Some(ref dibv5) = dibv5_bytes {
            let hmem = alloc_global_bytes(dibv5)?;
            if SetClipboardData(CF_DIBV5, hmem).is_null() {
                GlobalFree(hmem);
            } else {
                restored_any = true;
            }
        }
        if let Some(ref dib) = dib_bytes {
            let hmem = alloc_global_bytes(dib)?;
            if SetClipboardData(CF_DIB, hmem).is_null() {
                GlobalFree(hmem);
            } else {
                restored_any = true;
            }
        }
    }

    if !restored_any {
        return Err("No backup clipboard data available to restore".to_string());
    }

    backup.clear_files();
    let seq = unsafe { GetClipboardSequenceNumber() };
    Ok(seq)
}
