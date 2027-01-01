//! Dual-mode Windows per-user autostart: Registry Run key + Startup folder `.lnk`.

use serde::Serialize;
use std::collections::HashMap;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use winreg::enums::*;
use winreg::RegKey;

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "LumasyncStudio";
const SHORTCUT_NAME: &str = "LumasyncStudio.lnk";
const LEGACY_NAME: &str = "LumasyncStudio_开机自启.lnk";
const OFFICIAL_VALUE_NAME: &str = "MyLauncher";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize)]
pub struct AutostartStatus {
    pub supported: bool,
    pub enabled: bool,
    pub disabled_by_windows: bool,
    pub method: Option<String>, // "registry" | "startup_folder" | "both"
    pub command: Option<String>,
    pub expected: String,
    pub matches_current: bool,
    pub other_install: bool,
    pub can_rebind: bool,
    pub shortcut_path: String,
    pub shortcut_exists: bool,
    pub shortcut_command: Option<String>,
    pub official_autostart: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AutostartError {
    pub permission_denied: bool,
    pub message: String,
}

type ShortcutCacheKey = (String, u128, u64);
static SC_CACHE: OnceLock<Mutex<HashMap<ShortcutCacheKey, Option<(String, String)>>>> =
    OnceLock::new();

fn cache() -> &'static Mutex<HashMap<ShortcutCacheKey, Option<(String, String)>>> {
    SC_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn access_denied_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    message.contains("拒绝") || lower.contains("access") || lower.contains("permission denied")
}

pub fn startup_folder() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        return PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs\Startup");
    }
    if let Ok(program_data) = std::env::var("PROGRAMDATA") {
        return PathBuf::from(program_data)
            .join(r"Microsoft\Windows\Start Menu\Programs\Startup");
    }
    PathBuf::from(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Startup")
}

pub fn shortcut_path(folder: Option<&Path>) -> PathBuf {
    folder
        .map(Path::to_path_buf)
        .unwrap_or_else(startup_folder)
        .join(SHORTCUT_NAME)
}

fn existing_shortcut(folder: Option<&Path>) -> PathBuf {
    let path = shortcut_path(folder);
    let legacy = path.with_file_name(LEGACY_NAME);
    if !path.exists() && legacy.is_file() { legacy } else { path }
}

// Read Explorer's per-user state only. Never override a Task Manager disable.
fn disabled_by_windows(group: &str, name: &str) -> bool {
    let key = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\{group}");
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(key, KEY_READ)
        .and_then(|key| key.get_raw_value(name))
        .is_ok_and(|v| matches!(v.bytes.first(), Some(3 | 7)))
}

pub fn expected_parts(minimized: bool, autostart_broadcast: bool) -> (String, String, String) {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("LumasyncStudio.exe"));
    let exe_str = exe.to_string_lossy().to_string();
    let workdir = exe
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut flags = Vec::new();
    if minimized {
        flags.push("--minimized");
    }
    if autostart_broadcast {
        flags.push("--autostart-broadcast");
    }
    (exe_str, flags.join(" "), workdir)
}

pub fn expected_command(minimized: bool, autostart_broadcast: bool) -> String {
    let (target, args, _) = expected_parts(minimized, autostart_broadcast);
    if args.is_empty() {
        format!("\"{target}\"")
    } else {
        format!("\"{target}\" {args}")
    }
}

fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn run_ps(script: &str) -> Result<String, String> {
    let wrapped = format!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
         $OutputEncoding = [System.Text.Encoding]::UTF8; \
         {script}"
    );
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &wrapped])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("启动 PowerShell 失败: {e}"))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let out = String::from_utf8_lossy(&output.stdout).trim().to_string();
        return Err(if !err.is_empty() { err } else { out });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn read_reg_value(name: &str) -> (Option<String>, Option<String>) {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    match hkcu.open_subkey_with_flags(RUN_SUBKEY, KEY_READ) {
        Ok(key) => match key.get_value::<String, _>(name) {
            Ok(v) => (Some(v), None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, None),
            Err(e) => (None, Some(e.to_string())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, None),
        Err(e) => (None, Some(e.to_string())),
    }
}

fn read_shortcut(path: &Path) -> Option<(String, String)> {
    if !path.is_file() {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let key = (path.to_string_lossy().to_string(), mtime, meta.len());
    if let Ok(c) = cache().lock() {
        if let Some(hit) = c.get(&key) {
            return hit.clone();
        }
    }
    let script = format!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
         $sh = New-Object -ComObject WScript.Shell; \
         $sc = $sh.CreateShortcut({}); \
         [pscustomobject]@{{ target = [string]$sc.TargetPath; args = [string]$sc.Arguments }} | ConvertTo-Json -Compress",
        ps_quote(&path.to_string_lossy())
    );
    let parsed = run_ps(&script).ok().and_then(|out| {
        let v: serde_json::Value = serde_json::from_str(&out).ok()?;
        let t = v.get("target")?.as_str()?.trim().to_string();
        let a = v
            .get("args")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        Some((t, a))
    });
    if let Ok(mut c) = cache().lock() {
        if parsed.is_some() {
            c.retain(|k, _| k.0 != key.0);
            if c.len() >= 8 { c.clear(); }
            c.insert(key, parsed.clone());
        }
    }
    parsed
}

pub fn create_startup_shortcut(
    minimized: bool,
    autostart_broadcast: bool,
    folder: Option<&Path>,
) -> Result<PathBuf, AutostartError> {
    let (target, args, workdir) = expected_parts(minimized, autostart_broadcast);
    let lnk = existing_shortcut(folder);
    if let Some(parent) = lnk.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AutostartError {
            permission_denied: e.kind() == std::io::ErrorKind::PermissionDenied,
            message: format!("创建启动文件夹失败: {e}"),
        })?;
    }
    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
         $sh = New-Object -ComObject WScript.Shell; \
         $sc = $sh.CreateShortcut({}); \
         $sc.TargetPath = {}; \
         $sc.Arguments = {}; \
         $sc.WorkingDirectory = {}; \
         $sc.Description = 'Lumasync Studio'; \
         $sc.IconLocation = {}; \
         $sc.Save()",
        ps_quote(&lnk.to_string_lossy()),
        ps_quote(&target),
        ps_quote(&args),
        ps_quote(&workdir),
        ps_quote(&target),
    );
    if let Err(msg) = run_ps(&script) {
        let low = msg.to_ascii_lowercase();
        let denied = msg.contains("拒绝")
            || low.contains("access")
            || msg.contains("UnauthorizedAccess")
            || msg.contains("PermissionDenied");
        let clean = if denied {
            "启动文件夹拒绝写入，请检查当前用户的目录权限。".into()
        } else {
            format!("创建启动快捷方式失败：{msg}")
        };
        return Err(AutostartError {
            permission_denied: denied,
            message: clean,
        });
    }
    if !lnk.is_file() {
        return Err(AutostartError {
            permission_denied: true,
            message: "启动快捷方式未能写入（可能被安全软件拦截）".into(),
        });
    }
    if let Ok(mut c) = cache().lock() {
        c.clear();
    }
    Ok(lnk)
}

/// Create a ready-to-drag shortcut inside the app directory (always writable).
pub fn create_local_shortcut(
    minimized: bool,
    autostart_broadcast: bool,
    target_dir: &Path,
) -> Result<PathBuf, AutostartError> {
    let (target, args, workdir) = expected_parts(minimized, autostart_broadcast);
    let lnk = target_dir.join(SHORTCUT_NAME);
    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
         $sh = New-Object -ComObject WScript.Shell; \
         $sc = $sh.CreateShortcut({}); \
         $sc.TargetPath = {}; \
         $sc.Arguments = {}; \
         $sc.WorkingDirectory = {}; \
         $sc.Description = 'Lumasync Studio (拖入启动文件夹即可开机自启)'; \
         $sc.IconLocation = {}; \
         $sc.Save()",
        ps_quote(&lnk.to_string_lossy()),
        ps_quote(&target),
        ps_quote(&args),
        ps_quote(&workdir),
        ps_quote(&target),
    );
    run_ps(&script).map_err(|msg| AutostartError {
        permission_denied: false,
        message: format!("生成本地快捷方式失败：{msg}"),
    })?;
    if !lnk.is_file() {
        return Err(AutostartError {
            permission_denied: false,
            message: "本地快捷方式未能生成".into(),
        });
    }
    Ok(lnk)
}

fn remove_startup_shortcut_checked(folder: Option<&Path>) -> Result<bool, AutostartError> {
    let path = shortcut_path(folder);
    let removed = remove_link(&path)?;
    Ok(remove_link(&path.with_file_name(LEGACY_NAME))? || removed)
}

fn remove_link(lnk: &Path) -> Result<bool, AutostartError> {
    let metadata = match std::fs::symlink_metadata(&lnk) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return Err(AutostartError {
                permission_denied: e.kind() == std::io::ErrorKind::PermissionDenied
                    || e.raw_os_error() == Some(5),
                message: format!("检查启动快捷方式失败：{e}"),
            })
        }
    };
    if !metadata.file_type().is_file() {
        return Err(AutostartError {
            permission_denied: false,
            message: format!("启动项路径不是文件：{}", lnk.display()),
        });
    }
    std::fs::remove_file(&lnk).map_err(|e| AutostartError {
        permission_denied: e.kind() == std::io::ErrorKind::PermissionDenied
            || e.raw_os_error() == Some(5),
        message: format!("删除启动快捷方式失败：{e}"),
    })?;
    if let Ok(mut c) = cache().lock() {
        c.clear();
    }
    Ok(true)
}

// Only replace a stale path that clearly belongs to a generated Studio entry.
// A disconnected drive or lack of access is not evidence that we own a live copy.
pub(crate) fn missing_studio(exe: &str) -> bool {
    let path = Path::new(exe);
    path.is_absolute()
        && !exe.starts_with(['\\', '/'])
        && path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("LumasyncStudio.exe"))
        && path.ancestors().last().is_some_and(Path::is_dir)
        && matches!(path.try_exists(), Ok(false))
}

fn startup_target(command: &str) -> Option<&str> {
    let (path, flags) = command.trim().strip_prefix('"')?.split_once('"')?;
    flags.split_whitespace().all(|s| matches!(s, "--minimized" | "--autostart-broadcast")).then_some(path)
}

fn ownership(current: &str, registry: Option<&str>, link: Option<&str>, unreadable: bool) -> (bool, bool) {
    let mut foreign = unreadable;
    let mut stale = false;
    for entry in [registry, link].into_iter().flatten() {
        match startup_target(entry) {
            Some(path) if path.eq_ignore_ascii_case(current) => {}
            Some(path) if missing_studio(path) => stale = true,
            _ => foreign = true,
        }
    }
    (foreign, !foreign && stale)
}

pub fn status(minimized: bool, autostart_broadcast: bool, folder: Option<&Path>) -> AutostartStatus {
    let (command, err) = read_reg_value(VALUE_NAME);
    let (official, off_err) = read_reg_value(OFFICIAL_VALUE_NAME);
    let (exp_target, exp_args, _) = expected_parts(minimized, autostart_broadcast);
    let expected = expected_command(minimized, autostart_broadcast);

    let lnk = existing_shortcut(folder);
    let sc_exists = lnk.is_file();
    let sc_info = if sc_exists { read_shortcut(&lnk) } else { None };
    let sc_cmd = sc_info.as_ref().map(|(t, a)| {
        if a.is_empty() {
            format!("\"{t}\"")
        } else {
            format!("\"{t}\" {a}")
        }
    });

    let reg_matches = command
        .as_deref()
        .map(|c| c.trim().eq_ignore_ascii_case(expected.trim()))
        .unwrap_or(false);
    let sc_matches = sc_info
        .as_ref()
        .map(|(t, a)| {
            t.trim().eq_ignore_ascii_case(exp_target.trim())
                && a.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .eq_ignore_ascii_case(&exp_args)
        })
        .unwrap_or(false);

    let (other_install, can_rebind) = ownership(&exp_target, command.as_deref(), sc_cmd.as_deref(),
        err.is_some() || (sc_exists && sc_info.is_none()));
    let reg_disabled = command.is_some() && disabled_by_windows("Run", VALUE_NAME);
    let sc_disabled = sc_exists && folder.is_none()
        && disabled_by_windows("StartupFolder", lnk.file_name().and_then(|s| s.to_str()).unwrap_or(SHORTCUT_NAME));
    let usable = (reg_matches && !reg_disabled) || (sc_matches && !sc_disabled);
    let method = match (command.is_some(), sc_exists) {
        (true, true) => Some("both".into()),
        (true, false) => Some("registry".into()),
        (false, true) => Some("startup_folder".into()),
        (false, false) => None,
    };

    AutostartStatus {
        supported: true,
        enabled: command.is_some() || sc_exists,
        disabled_by_windows: !usable && (reg_disabled || sc_disabled),
        method,
        command,
        expected,
        matches_current: reg_matches || sc_matches,
        other_install,
        can_rebind,
        shortcut_path: lnk.to_string_lossy().to_string(),
        shortcut_exists: sc_exists,
        shortcut_command: sc_cmd,
        official_autostart: official,
        error: err.or(off_err),
    }
}

pub fn enable(
    minimized: bool,
    autostart_broadcast: bool,
    method: &str,
) -> Result<String, AutostartError> {
    if method == "startup_folder" {
        let p = create_startup_shortcut(minimized, autostart_broadcast, None)?;
        let (target, args, _) = expected_parts(minimized, autostart_broadcast);
        if !read_shortcut(&p).is_some_and(|(t, a)| t.eq_ignore_ascii_case(&target) && a == args) {
            return Err(AutostartError {
                permission_denied: false,
                message: "启动快捷方式回读失败，请检查目标路径和参数".into(),
            });
        }
        return Ok(p.to_string_lossy().to_string());
    }
    let command = expected_command(minimized, autostart_broadcast);
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu
        .open_subkey_with_flags(RUN_SUBKEY, KEY_SET_VALUE)
        .or_else(|_| hkcu.create_subkey_with_flags(RUN_SUBKEY, KEY_SET_VALUE).map(|(k, _)| k))
        .map_err(|e| AutostartError {
            permission_denied: e.kind() == std::io::ErrorKind::PermissionDenied
                || e.raw_os_error() == Some(5),
            message: format!("[WinError {:?}] {e}", e.raw_os_error()),
        })?;
    key.set_value(VALUE_NAME, &command).map_err(|e| AutostartError {
        permission_denied: e.kind() == std::io::ErrorKind::PermissionDenied
            || e.raw_os_error() == Some(5),
        message: format!("[WinError {:?}] {e}", e.raw_os_error()),
    })?;
    let (actual, error) = read_reg_value(VALUE_NAME);
    if actual.as_deref() != Some(command.as_str()) {
        return Err(AutostartError {
            permission_denied: actual.is_none(),
            message: error.unwrap_or_else(|| "启动项回读不一致，请检查 Windows 启动应用".into()),
        });
    }
    Ok(command)
}

pub fn refresh_existing(minimized: bool, autostart_broadcast: bool) -> Result<bool, AutostartError> {
    let (registry, read_error) = read_reg_value(VALUE_NAME);
    if let Some(error) = read_error {
        return Err(AutostartError {
            permission_denied: access_denied_message(&error),
            message: format!("读取开机自启注册表失败：{error}"),
        });
    }
    let startup_shortcut = existing_shortcut(None).is_file();
    if registry.is_none() && !startup_shortcut {
        return Ok(false);
    }
    if registry.is_some() {
        enable(minimized, autostart_broadcast, "registry")?;
    }
    if startup_shortcut {
        enable(minimized, autostart_broadcast, "startup_folder")?;
    }
    Ok(true)
}

pub fn disable() -> Result<bool, AutostartError> {
    let mut removed = false;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (existing, read_error) = read_reg_value(VALUE_NAME);
    if let Some(error) = read_error {
        return Err(AutostartError {
            permission_denied: access_denied_message(&error),
            message: format!("读取开机自启注册表失败：{error}"),
        });
    }
    if existing.is_some() {
        let key = hkcu
            .open_subkey_with_flags(RUN_SUBKEY, KEY_SET_VALUE)
            .map_err(|e| AutostartError {
                permission_denied: e.kind() == std::io::ErrorKind::PermissionDenied
                    || e.raw_os_error() == Some(5),
                message: format!("打开开机自启注册表失败：{e}"),
            })?;
        key.delete_value(VALUE_NAME).map_err(|e| AutostartError {
            permission_denied: e.kind() == std::io::ErrorKind::PermissionDenied
                || e.raw_os_error() == Some(5),
            message: format!("删除开机自启注册表项失败：{e}"),
        })?;
        removed = true;
    }
    if remove_startup_shortcut_checked(None)? {
        removed = true;
    }
    let (remaining, read_error) = read_reg_value(VALUE_NAME);
    if let Some(error) = read_error {
        return Err(AutostartError {
            permission_denied: access_denied_message(&error),
            message: format!("验证开机自启状态失败：{error}"),
        });
    }
    if remaining.is_some() || existing_shortcut(None).exists() {
        return Err(AutostartError {
            permission_denied: false,
            message: "开机自启项目仍然存在，未能确认关闭成功".into(),
        });
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_a_copy_never_takes_over_a_live_or_custom_entry() {
        let current = r"C:\new\LumasyncStudio.exe";
        let cmd = format!(r#""{current}" --minimized"#);
        assert_eq!(ownership(current, Some(&cmd), None, false), (false, false));
        let live = format!(r#""{}""#, std::env::current_exe().unwrap().display());
        assert_eq!(ownership(current, Some(&live), None, false), (true, false));
        assert_eq!(ownership(current, Some("custom --flags"), None, false), (true, false));
        let old = std::env::current_exe().unwrap().parent().unwrap().join("old portable/LumasyncStudio.exe");
        let moved = format!(r#""{}" --minimized"#, old.display());
        assert_eq!(ownership(current, None, Some(&moved), false), (false, true));
        assert_eq!(ownership(current, Some(&live), Some(&moved), false), (true, false));
        assert_eq!(ownership(current, None, Some(&moved), true), (true, false));
    }

    #[test]
    fn startup_folder_shortcut_roundtrip() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::current_dir()
            .unwrap()
            .join(format!(".test-autostart-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let lnk = create_startup_shortcut(true, true, Some(&dir)).expect("create lnk");
        assert!(lnk.is_file());
        let st = status(true, true, Some(&dir));
        assert!(st.shortcut_exists);
        assert!(st.enabled);
        assert!(st.matches_current, "expected={} sc={:?}", st.expected, st.shortcut_command);
        let legacy = dir.join(LEGACY_NAME);
        std::fs::rename(&lnk, &legacy).unwrap();
        let old = status(true, true, Some(&dir));
        assert!(old.shortcut_exists && old.matches_current);
        assert_eq!(old.shortcut_path, legacy.to_string_lossy());
        std::fs::copy(&legacy, &lnk).unwrap();
        assert!(remove_startup_shortcut_checked(Some(&dir)).unwrap());
        assert!(!lnk.exists() && !legacy.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shortcut_removal_reports_missing_and_removed() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::current_dir()
            .unwrap()
            .join(format!(".test-shortcut-remove-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!remove_startup_shortcut_checked(Some(&dir)).unwrap());
        let path = shortcut_path(Some(&dir));
        std::fs::write(&path, b"test").unwrap();
        assert!(remove_startup_shortcut_checked(Some(&dir)).unwrap());
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
