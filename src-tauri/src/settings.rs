//! Persistent app preferences and profile JSON management.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub fn app_root() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            // During `cargo test` or `target/release`, prefer workspace root when profiles/ exists nearby.
            if dir.join("profiles").is_dir() {
                return dir.to_path_buf();
            }
            if let Some(p) = dir.parent().and_then(|d| d.parent()).and_then(|d| d.parent()) {
                if p.join("profiles").is_dir() {
                    return p.to_path_buf();
                }
            }
            return dir.to_path_buf();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn profiles_dir() -> PathBuf {
    app_root().join("profiles")
}

pub fn user_plugins_dir() -> PathBuf {
    app_root().join("my_plugins")
}

pub fn cache_dir() -> PathBuf {
    app_root().join("cache")
}

pub fn settings_path() -> PathBuf {
    app_root().join("studio_settings.json")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub last_profile: String,
    pub port: String,
    pub theme: String,
    pub clock_font: String,
    pub wallpaper_path: String,
    pub autostart_broadcast: bool,
    pub start_minimized: bool,
    pub minimize_to_tray: bool,
    pub auto_dim_on_lock: bool,
    pub lock_action: String, // "blank" | "dim"
    pub lock_brightness: u8,
    pub idle_dim_minutes: u32,
    pub idle_brightness: u8,
    pub night_dim_enabled: bool,
    pub night_start: String,
    pub night_end: String,
    pub night_brightness: u8,
    pub local_api_enabled: bool,
    pub local_api_port: u16,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            last_profile: "default".into(),
            port: String::new(),
            theme: "industrial".into(),
            clock_font: "sans".into(),
            wallpaper_path: String::new(),
            autostart_broadcast: true,
            start_minimized: true,
            minimize_to_tray: true,
            auto_dim_on_lock: true,
            lock_action: "blank".into(),
            lock_brightness: 10,
            idle_dim_minutes: 0,
            idle_brightness: 15,
            night_dim_enabled: false,
            night_start: "23:00".into(),
            night_end: "07:00".into(),
            night_brightness: 20,
            local_api_enabled: true,
            local_api_port: 18428,
        }
    }
}

fn valid_hhmm(s: &str, fallback: &str) -> String {
    let t = s.trim();
    if t.len() == 5 && t.as_bytes()[2] == b':' {
        if let (Ok(h), Ok(m)) = (t[0..2].parse::<u8>(), t[3..5].parse::<u8>()) {
            if h < 24 && m < 60 {
                return t.to_string();
            }
        }
    }
    fallback.to_string()
}

impl AppSettings {
    pub fn normalize(mut self) -> Self {
        if self.last_profile.trim().is_empty() {
            self.last_profile = "default".into();
        }
        self.port = self.port.trim().to_string();
        let valid_themes = ["industrial", "oled", "cyber", "warm", "wallpaper"];
        if !valid_themes.contains(&self.theme.as_str()) {
            self.theme = "industrial".into();
        }
        let valid_fonts = ["sans", "mono", "flip"];
        if !valid_fonts.contains(&self.clock_font.as_str()) {
            self.clock_font = "sans".into();
        }
        if self.lock_action != "dim" {
            self.lock_action = "blank".into();
        }
        self.lock_brightness = self.lock_brightness.min(100);
        self.idle_dim_minutes = self.idle_dim_minutes.min(1440);
        self.idle_brightness = self.idle_brightness.min(100);
        self.night_start = valid_hhmm(&self.night_start, "23:00");
        self.night_end = valid_hhmm(&self.night_end, "07:00");
        self.night_brightness = self.night_brightness.min(100);
        if self.local_api_port < 1024 {
            self.local_api_port = 18428;
        }
        self
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str::<AppSettings>(&s).ok())
            .unwrap_or_default()
            .normalize()
    }

    pub fn save_to(&self, path: &Path) -> Result<Self, String> {
        let clean = self.clone().normalize();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
        }
        let json = serde_json::to_string_pretty(&clean).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| format!("写入设置失败: {e}"))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("保存设置失败: {e}"))?;
        Ok(clean)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfilePage {
    pub id: String,
    pub name: String,
    pub program: String,
    pub duration: f64,
    pub enabled: bool,
    pub settings: Map<String, Value>,
}

impl Default for ProfilePage {
    fn default() -> Self {
        Self {
            id: "page_0".into(),
            name: "新页面".into(),
            program: "clock_weather".into(),
            duration: 8.0,
            enabled: true,
            settings: Map::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub version: u32,
    pub name: String,
    pub brightness: u8,
    pub pages: Vec<ProfilePage>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            version: 1,
            name: "默认桌面主屏".into(),
            brightness: 100,
            pages: vec![
                ProfilePage {
                    id: "clock_default".into(),
                    name: "智能时钟 · 南京栖霞".into(),
                    program: "clock_weather".into(),
                    duration: 8.0,
                    enabled: true,
                    settings: serde_json::from_value(serde_json::json!({
                        "label": "LUMASYNC HUB",
                        "city": "南京栖霞",
                        "show_seconds": true
                    }))
                    .unwrap_or_default(),
                },
                ProfilePage {
                    id: "sys_default".into(),
                    name: "系统仪表盘".into(),
                    program: "system_monitor".into(),
                    duration: 8.0,
                    enabled: true,
                    settings: serde_json::from_value(serde_json::json!({
                        "network_refresh": 0.5,
                        "show_gpu": true
                    }))
                    .unwrap_or_default(),
                },
                ProfilePage {
                    id: "media_default".into(),
                    name: "正在播放 · 歌词".into(),
                    program: "now_playing".into(),
                    duration: 8.0,
                    enabled: true,
                    settings: serde_json::from_value(serde_json::json!({
                        "lyrics": true
                    }))
                    .unwrap_or_default(),
                },
                ProfilePage {
                    id: "focus_default".into(),
                    name: "专注番茄钟".into(),
                    program: "focus_timer".into(),
                    duration: 8.0,
                    enabled: true,
                    settings: serde_json::from_value(serde_json::json!({
                        "focus_minutes": 25.0,
                        "break_minutes": 5.0,
                        "task": "专注工作"
                    }))
                    .unwrap_or_default(),
                },
            ],
        }
    }
}

impl Profile {
    pub fn normalize(mut self) -> Self {
        self.brightness = self.brightness.min(100);
        if self.name.trim().is_empty() {
            self.name = "未命名方案".into();
        }
        for (i, p) in self.pages.iter_mut().enumerate() {
            if p.id.trim().is_empty() {
                p.id = format!("page_{i}");
            }
            if !p.duration.is_finite() || p.duration < 0.5 {
                p.duration = 0.5;
            }
            if p.name.trim().is_empty() {
                p.name = p.program.clone();
            }
        }
        self
    }

    pub fn load(stem: &str) -> Result<Self, String> {
        validate_profile_stem(stem)?;
        let path = profiles_dir().join(format!("{stem}.json"));
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("读取方案 {} 失败: {e}", path.display()))?;
        let profile: Profile = serde_json::from_str(&text)
            .map_err(|e| format!("解析方案 {} 失败: {e}", path.display()))?;
        Ok(profile.normalize())
    }

    pub fn save(&self, stem: &str) -> Result<Self, String> {
        validate_profile_stem(stem)?;
        let clean = self.clone().normalize();
        let dir = profiles_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建方案目录失败: {e}"))?;
        let path = dir.join(format!("{stem}.json"));
        let tmp = dir.join(format!("{stem}.json.tmp"));
        let json = serde_json::to_string_pretty(&clean).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, json).map_err(|e| format!("写入方案失败: {e}"))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("保存方案失败: {e}"))?;
        Ok(clean)
    }
}

fn validate_profile_stem(stem: &str) -> Result<(), String> {
    if stem.trim().is_empty()
        || stem == "."
        || stem == ".."
        || stem.chars().any(|ch| matches!(ch, '/' | '\\' | ':'))
    {
        return Err("方案名无效".into());
    }
    Ok(())
}

pub fn list_profile_stems() -> Vec<String> {
    let mut out = Vec::new();
    let dir = profiles_dir();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    out.push(stem.to_string());
                }
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_normalize_and_roundtrip() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::current_dir()
            .unwrap()
            .join(format!(".test-settings-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("studio_settings.json");
        let s = AppSettings {
            last_profile: "showcase".into(),
            lock_brightness: 250,
            night_start: "bad".into(),
            local_api_port: 80,
            ..AppSettings::default()
        };
        let saved = s.save_to(&path).unwrap();
        let loaded = AppSettings::load_from(&path);
        assert_eq!(loaded.last_profile, "showcase");
        assert_eq!(loaded.lock_brightness, 100);
        assert_eq!(loaded.night_start, "23:00");
        assert_eq!(loaded.local_api_port, 18428);
        assert_eq!(saved.local_api_port, loaded.local_api_port);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn profile_stem_rejects_path_components() {
        for stem in [
            "",
            "..",
            "../outside",
            r"..\outside",
            "nested/name",
            "C:outside",
        ] {
            assert!(validate_profile_stem(stem).is_err(), "accepted {stem:?}");
        }
        assert!(validate_profile_stem("showcase_中文-1").is_ok());
    }
}
