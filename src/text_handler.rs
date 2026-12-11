use crate::config::Config;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, MAX_PATH};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED,
};
use windows_sys::Win32::UI::Shell::{
    SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextLengthW, GetWindowTextW, IsWindowVisible,
};

pub const TEXT_SUBFOLDER: &str = ".clipoxide";
pub const MAX_TEXT_CLIPS: usize = 20;

#[derive(Debug, Clone)]
pub struct SavedTextResult {
    #[cfg_attr(not(test), allow(dead_code))]
    pub file_path: PathBuf,
    pub mention_text: String,
    pub line_count: usize,
    pub byte_size: usize,
}

pub fn should_convert_text(text: &str, config: &Config) -> bool {
    if !config.text_to_file_enabled {
        return false;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Prevent double-converting an existing single-line @file mention
    if trimmed.starts_with('@') && !trimmed.contains('\n') {
        return false;
    }
    text.len() >= config.text_min_chars || text.lines().count() >= config.text_min_lines
}

pub fn match_project_from_titles<'a>(
    titles: &[String],
    recent_dirs: &'a [PathBuf],
) -> Option<&'a PathBuf> {
    let antigravity_titles: Vec<String> = titles
        .iter()
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| t.contains("antigravity"))
        .collect();

    if antigravity_titles.is_empty() {
        return None;
    }

    let mut best: Option<(usize, &'a PathBuf)> = None;
    for dir in recent_dirs {
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower_name = name.to_ascii_lowercase();
        if lower_name.is_empty() {
            continue;
        }
        if antigravity_titles.iter().any(|t| t.contains(&lower_name)) {
            let score = lower_name.len();
            if best.is_none_or(|(b_score, _)| score > b_score) {
                best = Some((score, dir));
            }
        }
    }
    best.map(|(_, d)| d)
}

unsafe extern "system" fn enum_visible_titles_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if IsWindowVisible(hwnd) == 0 {
        return 1;
    }
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return 1;
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    if copied > 0 {
        let title = String::from_utf16_lossy(&buf[..copied as usize]);
        let titles = &mut *(lparam as *mut Vec<String>);
        titles.push(title);
    }
    1
}

fn collect_visible_window_titles() -> Vec<String> {
    let mut titles = Vec::new();
    unsafe {
        EnumWindows(
            Some(enum_visible_titles_cb),
            &mut titles as *mut Vec<String> as LPARAM,
        );
    }
    titles
}

pub fn resolve_target_project_dir(config: &Config) -> Option<PathBuf> {
    if config.text_auto_match_window && !config.recent_project_dirs.is_empty() {
        let titles = collect_visible_window_titles();
        if let Some(matched) = match_project_from_titles(&titles, &config.recent_project_dirs) {
            if matched.is_dir() {
                return Some(matched.clone());
            }
        }
    }
    config
        .active_project_dir
        .as_ref()
        .filter(|d| d.is_dir())
        .cloned()
}

fn prune_old_text_clips(dir: &Path, keep: usize) {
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
            let name = path.file_name()?.to_str()?;
            if !name.starts_with("clip_") || !name.ends_with(".txt") {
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

fn ensure_local_git_exclude(project_dir: &Path) {
    let git_dir = project_dir.join(".git");
    if !git_dir.is_dir() {
        return;
    }
    let info_dir = git_dir.join("info");
    if fs::create_dir_all(&info_dir).is_err() {
        return;
    }
    let exclude_path = info_dir.join("exclude");
    let existing = fs::read_to_string(&exclude_path).unwrap_or_default();
    let already_listed = existing
        .lines()
        .any(|line| line.trim() == ".clipoxide/" || line.trim() == ".clipoxide");
    if !already_listed {
        let mut updated = existing;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(".clipoxide/\n");
        let _ = fs::write(exclude_path, updated);
    }
}

pub fn save_text_to_project(text: &str, project_dir: &Path) -> Result<SavedTextResult, String> {
    let target_dir = project_dir.join(TEXT_SUBFOLDER);
    fs::create_dir_all(&target_dir)
        .map_err(|e| format!("Failed to create {TEXT_SUBFOLDER} dir: {e}"))?;
    ensure_local_git_exclude(project_dir);

    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut filename = format!("clip_{millis}.txt");
    let mut file_path = target_dir.join(&filename);
    if file_path.exists() {
        let mut suffix = 1u32;
        while file_path.exists() {
            filename = format!("clip_{millis}_{suffix}.txt");
            file_path = target_dir.join(&filename);
            suffix += 1;
        }
    }

    fs::write(&file_path, text.as_bytes())
        .map_err(|e| format!("Failed to write clip text file: {e}"))?;
    prune_old_text_clips(&target_dir, MAX_TEXT_CLIPS);

    let line_count = text.lines().count().max(1);
    let byte_size = text.len();
    let mention_text = format!("@{TEXT_SUBFOLDER}/{filename}");

    Ok(SavedTextResult {
        file_path,
        mention_text,
        line_count,
        byte_size,
    })
}

pub fn pick_folder_dialog(owner: HWND, title: &str) -> Option<PathBuf> {
    let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let mut display_name = [0u16; MAX_PATH as usize];

    unsafe {
        let _ = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let bi = BROWSEINFOW {
            hwndOwner: owner,
            pidlRoot: std::ptr::null_mut(),
            pszDisplayName: display_name.as_mut_ptr(),
            lpszTitle: title_wide.as_ptr(),
            ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
            lpfn: None,
            lParam: 0,
            iImage: 0,
        };
        let pidl = SHBrowseForFolderW(&bi);
        if pidl.is_null() {
            return None;
        }
        let mut path_buf = [0u16; MAX_PATH as usize];
        let ok = SHGetPathFromIDListW(pidl, path_buf.as_mut_ptr());
        CoTaskMemFree(pidl as *const core::ffi::c_void);
        if ok == 0 {
            return None;
        }
        let len = path_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(path_buf.len());
        let path_str = String::from_utf16_lossy(&path_buf[..len]);
        if path_str.is_empty() {
            None
        } else {
            Some(PathBuf::from(path_str))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_by_chars_and_lines() {
        let mut cfg = Config {
            text_min_chars: 100,
            text_min_lines: 5,
            ..Default::default()
        };

        assert!(!should_convert_text("hello world", &cfg));

        let long_chars = "a".repeat(100);
        assert!(should_convert_text(&long_chars, &cfg));

        let many_lines = "a\nb\nc\nd\ne";
        assert!(should_convert_text(many_lines, &cfg));

        cfg.text_to_file_enabled = false;
        assert!(!should_convert_text(&long_chars, &cfg));
    }

    #[test]
    fn skips_existing_at_mention() {
        let cfg = Config {
            text_min_chars: 10,
            ..Default::default()
        };
        assert!(!should_convert_text("@.clipoxide/clip_123456.txt", &cfg));
        assert!(should_convert_text("@decorator\nline2\nline3\n0123456789", &cfg));
    }

    #[test]
    fn saves_utf8_file_and_prunes_old_clips() {
        let proj = std::env::temp_dir().join(format!(
            "clipoxide_text_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&proj);
        fs::create_dir_all(&proj).unwrap();

        let sub = proj.join(TEXT_SUBFOLDER);
        fs::create_dir_all(&sub).unwrap();
        // Create 22 dummy older files
        for i in 0..22 {
            let p = sub.join(format!("clip_{i:04}.txt"));
            fs::write(&p, "old").unwrap();
        }

        let res = save_text_to_project("line 1\nline 2\nline 3", &proj).expect("save text");
        assert!(res.file_path.exists());
        assert!(res.mention_text.starts_with("@.clipoxide/clip_"));
        assert!(res.mention_text.ends_with(".txt"));
        assert_eq!(res.line_count, 3);
        assert_eq!(fs::read_to_string(&res.file_path).unwrap(), "line 1\nline 2\nline 3");

        let count = fs::read_dir(&sub).unwrap().count();
        assert_eq!(count, MAX_TEXT_CLIPS);

        let _ = fs::remove_dir_all(&proj);
    }

    #[test]
    fn matches_window_title_to_recent_project_folder() {
        let dirs = vec![
            PathBuf::from("C:\\Projects\\App"),
            PathBuf::from("C:\\Projects\\ClipOxide"),
        ];
        let titles = vec![
            "Notepad".to_string(),
            "ClipOxide - Antigravity".to_string(),
        ];
        let matched = match_project_from_titles(&titles, &dirs);
        assert_eq!(matched, Some(&PathBuf::from("C:\\Projects\\ClipOxide")));

        let no_ag_titles = vec!["ClipOxide - Notepad".to_string()];
        assert_eq!(match_project_from_titles(&no_ag_titles, &dirs), None);
    }

    #[test]
    fn adds_local_git_exclude_idempotently() {
        let proj = std::env::temp_dir().join(format!(
            "clipoxide_git_excl_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&proj);
        fs::create_dir_all(proj.join(".git")).unwrap();

        ensure_local_git_exclude(&proj);
        ensure_local_git_exclude(&proj);

        let excl = fs::read_to_string(proj.join(".git").join("info").join("exclude")).unwrap();
        assert_eq!(excl.matches(".clipoxide/").count(), 1);

        let _ = fs::remove_dir_all(&proj);
    }
}
