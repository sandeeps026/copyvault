//! User configuration, Windows startup registry, OS theme/accent detection, and logging.

use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::ptr;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_SZ,
};

pub const APP_NAME: &str = "CopyVault";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub max_history: usize,
    pub hotkey: String,
    pub theme: String, // "windows" | "obsidian" | "light" | "oled"
    pub popup_position: String, // "center" | "cursor"
    pub auto_hide: bool,
    pub ollama_enabled: bool,
    pub ollama_url: String,
    pub ollama_model: String,
    pub redaction_enabled: bool, // blur secrets in UI
    pub mask_on_paste: bool,     // mask secrets when pasting
    pub startup: bool,
    pub smart_suggestions: bool,
    pub encrypt_storage: bool,
    pub paused: bool,
    pub ignored_apps: Vec<String>,
    pub first_run: bool,
    pub first_run_welcome_shown: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_history: 1000,
            hotkey: "ctrl+shift+v".to_string(),
            theme: "windows".to_string(),
            popup_position: "center".to_string(),
            auto_hide: true,
            ollama_enabled: false,
            ollama_url: "http://localhost:11434".to_string(),
            ollama_model: "llama3.2".to_string(),
            redaction_enabled: true,
            mask_on_paste: false,
            startup: true,
            smart_suggestions: true,
            encrypt_storage: false,
            paused: false,
            ignored_apps: vec![
                "keepass".to_string(),
                "1password".to_string(),
                "bitwarden".to_string(),
                "lastpass".to_string(),
            ],
            first_run: true,
            first_run_welcome_shown: false,
        }
    }
}

pub fn app_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join(APP_NAME);
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn config_path() -> PathBuf {
    app_dir().join("config.json")
}

pub fn db_path() -> PathBuf {
    app_dir().join("clipboard.db")
}

pub fn log_path() -> PathBuf {
    app_dir().join("copyvault.log")
}

pub fn thumb_dir() -> PathBuf {
    let d = app_dir().join("thumbnails");
    let _ = fs::create_dir_all(&d);
    d
}

pub fn load_config() -> Config {
    let p = config_path();
    let mut cfg = if let Ok(text) = fs::read_to_string(&p) {
        serde_json::from_str::<Config>(&text).unwrap_or_default()
    } else {
        Config::default()
    };
    if cfg.max_history < 50 {
        cfg.max_history = 50;
    }
    if cfg.theme == "dark" {
        cfg.theme = "obsidian".to_string();
    }
    cfg
}

pub fn save_config(cfg: &Config) -> Result<(), String> {
    let json = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    fs::write(config_path(), json).map_err(|e| e.to_string())
}

pub fn log(msg: &str) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path()) {
        let _ = writeln!(f, "{msg}");
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn set_startup(enabled: bool) {
    let key_path = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let val_name = to_wide(APP_NAME);
    let mut hkey: HKEY = ptr::null_mut();
    let res = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, key_path.as_ptr(), 0, KEY_SET_VALUE, &mut hkey) };
    if res != 0 {
        return;
    }
    if enabled {
        if let Ok(exe) = std::env::current_exe() {
            let cmd = format!("\"{}\"", exe.to_string_lossy());
            let wcmd = to_wide(&cmd);
            unsafe {
                RegSetValueExW(
                    hkey,
                    val_name.as_ptr(),
                    0,
                    REG_SZ,
                    wcmd.as_ptr() as *const u8,
                    (wcmd.len() * 2) as u32,
                );
            }
        }
    } else {
        unsafe {
            RegDeleteValueW(hkey, val_name.as_ptr());
        }
    }
    unsafe {
        RegCloseKey(hkey);
    }
}

pub fn is_windows_dark() -> bool {
    let key_path = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let val_name = to_wide("AppsUseLightTheme");
    let mut hkey: HKEY = ptr::null_mut();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, key_path.as_ptr(), 0, KEY_READ, &mut hkey) } != 0 {
        return true;
    }
    let mut data: u32 = 0;
    let mut size: u32 = 4;
    let mut ty: u32 = REG_DWORD;
    let res = unsafe {
        RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            ptr::null(),
            &mut ty,
            &mut data as *mut u32 as *mut u8,
            &mut size,
        )
    };
    unsafe {
        RegCloseKey(hkey);
    }
    if res == 0 {
        data == 0
    } else {
        true
    }
}

pub fn windows_accent_hex() -> String {
    let key_path = to_wide(r"Software\Microsoft\Windows\DWM");
    let val_name = to_wide("ColorizationColor");
    let mut hkey: HKEY = ptr::null_mut();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, key_path.as_ptr(), 0, KEY_READ, &mut hkey) } != 0 {
        return "#60a5fa".to_string();
    }
    let mut data: u32 = 0;
    let mut size: u32 = 4;
    let mut ty: u32 = REG_DWORD;
    let res = unsafe {
        RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            ptr::null(),
            &mut ty,
            &mut data as *mut u32 as *mut u8,
            &mut size,
        )
    };
    unsafe {
        RegCloseKey(hkey);
    }
    if res == 0 {
        let r = (data >> 16) & 0xFF;
        let g = (data >> 8) & 0xFF;
        let b = data & 0xFF;
        // Avoid overly dark/muted accent colors
        if r + g + b < 110 {
            return "#60a5fa".to_string();
        }
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        "#60a5fa".to_string()
    }
}

pub fn resolved_theme(setting: &str) -> &'static str {
    match setting {
        "light" => "light",
        "oled" => "oled",
        "obsidian" | "dark" => "obsidian",
        _ => {
            if is_windows_dark() {
                "obsidian"
            } else {
                "light"
            }
        }
    }
}
