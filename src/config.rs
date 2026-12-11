use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_SZ,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    Png,
    Jpeg,
    WebP,
}

impl OutputFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::WebP => "WebP",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::WebP => "webp",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResizeMode {
    None,
    Percentage,
    MaxDimension,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub enabled: bool,
    pub format: OutputFormat,
    pub quality: u8,
    pub resize_mode: ResizeMode,
    pub resize_percentage: u8,
    pub max_dimension: u32,
    pub show_badge: bool,
    pub start_with_windows: bool,
    pub text_to_file_enabled: bool,
    pub text_min_chars: usize,
    pub text_min_lines: usize,
    pub text_auto_match_window: bool,
    pub active_project_dir: Option<PathBuf>,
    pub recent_project_dirs: Vec<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            format: OutputFormat::WebP,
            quality: 82,
            resize_mode: ResizeMode::None,
            resize_percentage: 75,
            max_dimension: 1920,
            show_badge: true,
            start_with_windows: false,
            text_to_file_enabled: true,
            text_min_chars: 1500,
            text_min_lines: 30,
            text_auto_match_window: true,
            active_project_dir: None,
            recent_project_dirs: Vec::new(),
        }
    }
}

impl Config {
    pub fn sanitized(mut self) -> Self {
        self.quality = self.quality.clamp(10, 100);
        self.resize_percentage = self.resize_percentage.clamp(10, 99);
        self.max_dimension = self.max_dimension.clamp(128, 8192);
        self.text_min_chars = self.text_min_chars.clamp(100, 100_000);
        self.text_min_lines = self.text_min_lines.clamp(5, 5_000);
        self.recent_project_dirs.truncate(5);
        self
    }

    pub fn set_active_project_dir(&mut self, dir: PathBuf) {
        self.recent_project_dirs.retain(|d| d != &dir);
        self.recent_project_dirs.insert(0, dir.clone());
        self.recent_project_dirs.truncate(5);
        self.active_project_dir = Some(dir);
    }

    pub fn config_path() -> PathBuf {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata).join("ClipOxide").join("config.toml");
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                return dir.join("config.toml");
            }
        }
        PathBuf::from("config.toml")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::config_path())
    }

    pub fn load_from(path: &PathBuf) -> Self {
        match fs::read_to_string(path) {
            Ok(contents) => toml::from_str::<Config>(&contents)
                .map(Config::sanitized)
                .unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::config_path())
    }

    pub fn save_to(&self, path: &PathBuf) -> Result<(), String> {
        let clean = self.clone().sanitized();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("Failed to create config dir: {e}"))?;
        }
        let content =
            toml::to_string_pretty(&clean).map_err(|e| format!("Failed to serialize config: {e}"))?;
        fs::write(path, content).map_err(|e| format!("Failed to write config: {e}"))
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Synchronizes the `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` registry value
/// `"ClipOxide"` to launch the current executable at sign-in when `enable` is true.
pub fn sync_autostart(enable: bool) -> Result<(), String> {
    let subkey = to_wide_null("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let value_name = to_wide_null("ClipOxide");
    let mut hkey: HKEY = std::ptr::null_mut();

    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(format!("RegOpenKeyExW failed with code {status}"));
    }

    let result = if enable {
        let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
        let quoted = format!("\"{}\"", exe.display());
        let wide_val = to_wide_null(&quoted);
        let byte_len = (wide_val.len() * std::mem::size_of::<u16>()) as u32;
        let set_status = unsafe {
            RegSetValueExW(
                hkey,
                value_name.as_ptr(),
                0,
                REG_SZ,
                wide_val.as_ptr() as *const u8,
                byte_len,
            )
        };
        if set_status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("RegSetValueExW failed with code {set_status}"))
        }
    } else {
        let del_status = unsafe { RegDeleteValueW(hkey, value_name.as_ptr()) };
        if del_status == ERROR_SUCCESS || del_status == 2 {
            Ok(())
        } else {
            Err(format!("RegDeleteValueW failed with code {del_status}"))
        }
    };

    unsafe {
        RegCloseKey(hkey);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_and_sanitization() {
        let temp_dir = std::env::temp_dir().join(format!(
            "clipoxide_cfg_test_{}",
            std::process::id()
        ));
        let path = temp_dir.join("config.toml");
        let _ = fs::remove_dir_all(&temp_dir);

        let mut cfg = Config {
            enabled: false,
            format: OutputFormat::Jpeg,
            quality: 150,
            resize_mode: ResizeMode::MaxDimension,
            resize_percentage: 5,
            max_dimension: 99999,
            show_badge: false,
            start_with_windows: true,
            text_to_file_enabled: true,
            text_min_chars: 10,
            text_min_lines: 99999,
            text_auto_match_window: false,
            active_project_dir: None,
            recent_project_dirs: Vec::new(),
        };
        for i in 0..7 {
            cfg.set_active_project_dir(PathBuf::from(format!("C:\\proj_{i}")));
        }
        // Re-selecting an existing dir moves it to front without duplicating
        cfg.set_active_project_dir(PathBuf::from("C:\\proj_3"));
        assert_eq!(cfg.recent_project_dirs.len(), 5);
        assert_eq!(cfg.recent_project_dirs[0], PathBuf::from("C:\\proj_3"));
        assert_eq!(cfg.active_project_dir, Some(PathBuf::from("C:\\proj_3")));

        cfg.save_to(&path).expect("save config");

        let loaded = Config::load_from(&path);
        assert!(!loaded.enabled);
        assert_eq!(loaded.format, OutputFormat::Jpeg);
        assert_eq!(loaded.quality, 100);
        assert_eq!(loaded.resize_mode, ResizeMode::MaxDimension);
        assert_eq!(loaded.resize_percentage, 10);
        assert_eq!(loaded.max_dimension, 8192);
        assert!(!loaded.show_badge);
        assert!(loaded.start_with_windows);
        assert_eq!(loaded.text_min_chars, 100);
        assert_eq!(loaded.text_min_lines, 5000);
        assert!(!loaded.text_auto_match_window);
        assert_eq!(loaded.recent_project_dirs.len(), 5);

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
