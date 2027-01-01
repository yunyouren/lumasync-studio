//! Persistent app preferences and profile JSON management.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub fn program_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(resolve_program_dir).clone()
}

fn resolve_program_dir() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().unwrap_or_else(|| Path::new("."));
    // Only Cargo's own development output may look up the project tree.
    // A partially extracted copy must never adopt unrelated parent profiles.
    if !dir.join("profiles").is_dir() && exe.file_name().is_some_and(|x| x == "lumasync-studio.exe") {
        if let Some(target) = dir.parent().filter(|p| p.ends_with("src-tauri/target")) {
            if let Some(root) = target.parent().and_then(Path::parent) {
                if root.join("profiles").is_dir() { return root.to_owned(); }
            }
        }
    }
    dir.to_owned()
}

pub fn app_root() -> PathBuf {
    // Keep a stable destination if a removable drive is temporarily unavailable.
    // Recheck the marker on the next launch, never during rendering or saving.
    static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        let dir = program_dir();
        let data = dir.join("data");
        if data.is_dir() { data } else { dir }
    }).clone()
}

pub fn media_path(raw: &str) -> PathBuf {
    let raw = raw.trim();
    if raw == "demo_poster.png" { program_dir().join(raw) }
    else { app_root().join(raw) }
}

pub fn relative_path(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(p) if !p.as_os_str().is_empty() => p.to_string_lossy().replace('\\', "/"),
        _ => path.to_string_lossy().into_owned(),
    }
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
    pub follow_display: bool,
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
            follow_display: true,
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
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
            p.duration = if p.duration.is_finite() { p.duration.clamp(0.5, 86400.) } else { 0.5 };
            crate::programs::normalize_fields(p);
            if p.name.trim().is_empty() {
                p.name = p.program.clone();
            }
        }
        self
    }

    pub fn load(stem: &str) -> Result<Self, String> {
        Self::load_from(&profiles_dir(), stem)
    }

    pub(crate) fn load_from(dir: &Path, stem: &str) -> Result<Self, String> {
        validate_profile_stem(stem)?;
        let path = dir.join(format!("{stem}.json"));
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("读取方案 {} 失败: {e}", path.display()))?;
        let profile: Profile = serde_json::from_str(&text)
            .map_err(|e| format!("解析方案 {} 失败: {e}", path.display()))?;
        Ok(profile.normalize())
    }

    fn save_to(&self, dir: &Path, stem: &str, create: bool) -> Result<Self, String> {
        use std::io::Write;
        validate_profile_stem(stem)?;
        let clean = self.clone().normalize();
        std::fs::create_dir_all(dir).map_err(|e| format!("创建方案目录失败: {e}"))?;
        let path = dir.join(format!("{stem}.json"));
        let json = serde_json::to_vec_pretty(&clean).map_err(|e| e.to_string())?;
        if create {
            // create_new also rejects case aliases on Windows, even in a race.
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)
                .map_err(|e| if e.kind() == std::io::ErrorKind::AlreadyExists {
                    "已有同名方案，请换一个名称".to_string()
                } else { format!("创建方案失败: {e}") })?;
            if let Err(e) = file.write_all(&json).and_then(|_| file.sync_data()) {
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Err(format!("写入新方案失败: {e}"));
            }
        } else {
            // Stage beside the original so the replacement stays on one volume.
            // A sharing violation must leave the original intact and retryable.
            let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)
                .map_err(|e| format!("无法创建方案临时文件 · {e}"))?;
            let result = file.write_all(&json).and_then(|_| file.sync_all());
            drop(file);
            if let Err(e) = result.and_then(|_| std::fs::rename(&tmp, &path)) {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("保存方案「{stem}」失败 · {e}"));
            }
        }
        Ok(clean)
    }
}

pub(crate) fn validate_profile_stem(stem: &str) -> Result<(), String> {
    let base = stem.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ["COM", "LPT"].iter().any(|prefix|
            base.strip_prefix(prefix).is_some_and(|s| s.chars().count() == 1 && "123456789¹²³".contains(s)));
    if stem.is_empty() || stem.trim() != stem || stem.ends_with('.') || device
        || stem.encode_utf16().count() > 160
        || stem.chars().any(|ch| ch.is_control() || r#"\/:*?"<>|"#.contains(ch))
    {
        return Err("方案名称无效，请避开特殊字符、保留名和末尾的点或空格".into());
    }
    Ok(())
}

pub fn list_profile_stems() -> Vec<String> {
    list_in(&profiles_dir())
}

fn list_in(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() && p.extension().is_some_and(|s| s.eq_ignore_ascii_case("json")) {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    if validate_profile_stem(stem).is_ok() {
                        out.push(stem.to_string());
                    }
                }
            }
        }
    }
    out.sort();
    out
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProfileAction { Load, Save, Copy, Rename, Delete }

#[derive(Serialize)]
pub struct Selection {
    pub profile_stem: String,
    pub profile: Profile,
    pub profiles: Vec<String>,
}

// Complete the disk operations before changing the active broadcast or the editor.
// The caller serializes changes to the current stem and settings.
pub fn change_profile(
    root: &Path, settings: &mut AppSettings, current: &str, action: ProfileAction,
    target: &str, draft: Option<Profile>,
) -> Result<Selection, String> {
    use ProfileAction::*;
    validate_profile_stem(current)?;
    let dir = root.join("profiles");
    let old = dir.join(format!("{current}.json"));
    let creating = matches!(action, Copy | Rename);
    let (stem, profile) = match action {
        Load => (target.to_owned(), Profile::load_from(&dir, target)?),
        Save => (current.to_owned(), draft.ok_or("缺少要保存的内容")?.save_to(&dir, current, false)?),
        Copy | Rename => {
            validate_profile_stem(target)?;
            if target.to_lowercase().ends_with(".json") {
                return Err("名称无需填写 .json 扩展名".into());
            }
            let mut p = if matches!(action, Rename) {
                Profile::load_from(&dir, current)?
            } else { draft.ok_or("缺少要复制的内容")? };
            p.name = target.to_owned();
            (target.to_owned(), p.save_to(&dir, target, true)?)
        }
        Delete => {
            let next = list_in(&dir).into_iter()
                .filter(|s| s.to_lowercase() != current.to_lowercase())
                .find_map(|s| Profile::load_from(&dir, &s).ok().map(|p| (s, p)))
                .ok_or("至少保留一个可用方案")?;
            std::fs::create_dir_all(dir.join(".trash")).map_err(|e| format!("无法创建回收目录: {e}"))?;
            next
        }
    };
    let mut updated = settings.clone();
    updated.last_profile = stem.clone();
    let path = root.join("studio_settings.json");
    let result = (|| -> Result<(), String> {
        if settings.last_profile != stem || !path.is_file() { updated.save_to(&path)?; }
        let remove = match action {
            Rename => std::fs::remove_file(&old),
            Delete => {
                let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default().as_nanos();
                let archive = dir.join(".trash").join(format!("{nonce}-{current}.json"));
                std::fs::rename(&old, archive)
            }
            _ => Ok(()),
        };
        if let Err(e) = remove {
            settings.save_to(&path).map_err(|undo| format!("方案操作失败: {e}，恢复偏好设置失败: {undo}"))?;
            return Err(format!("无法移动原方案: {e}"));
        }
        Ok(())
    })();
    if let Err(e) = result {
        if creating { let _ = std::fs::remove_file(dir.join(format!("{stem}.json"))); }
        return Err(e);
    }
    *settings = updated;
    Ok(Selection { profile_stem: stem, profile, profiles: list_in(&dir) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_limits_apply_on_import_and_save() {
        let mut profile = Profile::default();
        for (program, key, raw, expected) in [
            ("focus_timer", "focus_minutes", "-15", 1.),
            ("focus_timer", "focus_minutes", "1e200", 240.),
            ("focus_timer", "break_minutes", "-2", 0.),
            ("focus_timer", "break_minutes", "NaN", 5.),
            ("ticker", "size", "4", 18.),
            ("ticker", "size", "42.6", 43.),
            ("ticker", "speed", "999", 160.),
            ("gallery", "interval", "999", 120.),
        ] {
            let p = &mut profile.pages[0];
            p.program = program.into();
            p.duration = 100000.;
            p.settings.insert(key.into(), raw.into());
            profile = profile.normalize();
            assert_eq!(profile.pages[0].settings[key].as_f64(), Some(expected));
            assert_eq!(profile.pages[0].duration, 86400.);
        }
    }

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
    fn profile_management_preserves_original_and_only_deletes_into_trash() {
        let root = std::env::current_exe().unwrap().parent().unwrap().join(format!(
            "profiles-test-{}-{}", std::process::id(), std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let dir = root.join("profiles");
        let mut s = AppSettings::default();
        let mut p = Profile { brightness: 53, ..Profile::default() };
        let act = |s: &mut AppSettings, op, name, draft| {
            let current = s.last_profile.clone();
            change_profile(&root, s, &current, op, name, draft)
        };
        use ProfileAction::*;
        act(&mut s, Save, "", Some(p.clone())).unwrap();
        let original = std::fs::read(dir.join("default.json")).unwrap();
        assert!(act(&mut s, Delete, "", None).is_err());
        assert!(act(&mut s, Copy, "DeFaUlT", Some(p.clone())).is_err());
        assert!(act(&mut s, Copy, "../bad", Some(p.clone())).is_err());
        p.brightness = 85;
        let copy = act(&mut s, Copy, "暖灰", Some(p)).unwrap();
        assert_eq!(s.last_profile, "暖灰");
        assert_eq!(copy.profile.brightness, 85);
        assert_eq!(copy.profiles.len(), 2);
        assert!(act(&mut s, Rename, "default", None).is_err());
        act(&mut s, Rename, "阅读", None).unwrap();
        assert_eq!(s.last_profile, "阅读");
        assert!(!dir.join("暖灰.json").exists());
        assert_eq!(Profile::load_from(&dir, "阅读").unwrap().name, "阅读");
        assert_eq!(AppSettings::load_from(&root.join("studio_settings.json")).last_profile, "阅读");
        let deleted = act(&mut s, Delete, "", None).unwrap();
        assert_eq!(deleted.profile.brightness, 53);
        assert_eq!(deleted.profiles, vec!["default"]);
        assert_eq!(std::fs::read_dir(dir.join(".trash")).unwrap().count(), 1);
        assert_eq!(original, std::fs::read(dir.join("default.json")).unwrap());
        std::fs::write(dir.join("broken.json"), "{").unwrap();
        assert!(act(&mut s, Delete, "", None).is_err());
        assert!(act(&mut s, Load, "broken", None).is_err());
        std::fs::create_dir(root.join("studio_settings.json.tmp")).unwrap();
        assert!(act(&mut s, Copy, "回滚", Some(Profile::default())).is_err());
        assert!(!dir.join("回滚.json").exists());
        assert_eq!(s.last_profile, "default");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn autosave_retries_after_sharing_violation_without_truncating_original() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::current_exe().unwrap().parent().unwrap().join(format!("studio-save-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let mut p = Profile::default();
        p.save_to(&dir, "工作", true).unwrap();
        let path = dir.join("工作.json");
        let original = std::fs::read(&path).unwrap();
        let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        p.pages[0].name = "最新的修改".into();
        assert!(p.save_to(&dir, "工作", false).is_err());
        drop(lock);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), original);
        p.save_to(&dir, "工作", false).unwrap();
        assert_eq!(Profile::load_from(&dir, "工作").unwrap(), p);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn profile_stem_rejects_path_components() {
        for stem in [
            "",
            "..",
            "../outside",
            r"..\outside",
            "nested/name",
            "C:outside", "NUL", "com4.a", "AUX", "PRN", "file.", "Lpt²", " ?", "x\n", "x*",
        ] {
            assert!(validate_profile_stem(stem).is_err(), "accepted {stem:?}");
        }
        assert!(validate_profile_stem("showcase_中文-1").is_ok());
    }
}
