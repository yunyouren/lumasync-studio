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
const OFFICIAL_VALUE_NAME: &str = "MyLauncher";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize)]
pub struct AutostartStatus {
    pub supported: bool,
    pub enabled: bool,
    pub method: Option<String>, // "registry" | "startup_folder" | "both"
    pub command: Option<String>,
    pub expected: String,
    pub matches_current: bool,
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

pub fn startup_folder() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        return PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs\Startup");
    }
    PathBuf::from(r"C:\Users\Public\Startup")
}

pub fn shortcut_path(folder: Option<&Path>) -> PathBuf {
    folder
        .map(Path::to_path_buf)
        .unwrap_or_else(startup_folder)
        .join(SHORTCUT_NAME)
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
        c.insert(key, parsed.clone());
    }
    parsed
}

pub fn create_startup_shortcut(
    minimized: bool,
    autostart_broadcast: bool,
    folder: Option<&Path>,
) -> Result<PathBuf, AutostartError> {
    let (target, args, workdir) = expected_parts(minimized, autostart_broadcast);
    let lnk = shortcut_path(folder);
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
            "启动文件夹写入被安全软件拦截（UnauthorizedAccessException），请在火绒信任区放行 LumasyncStudio.exe，或点击「生成快捷方式并打开目录」手动拖入。".into()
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
    let lnk = target_dir.join("LumasyncStudio_开机自启.lnk");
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

pub fn remove_startup_shortcut(folder: Option<&Path>) -> bool {
    let lnk = shortcut_path(folder);
    if !lnk.is_file() {
        return false;
    }
    let ok = std::fs::remove_file(&lnk).is_ok();
    if let Ok(mut c) = cache().lock() {
        c.clear();
    }
    ok
}

pub fn status(minimized: bool, autostart_broadcast: bool, folder: Option<&Path>) -> AutostartStatus {
    let (command, err) = read_reg_value(VALUE_NAME);
    let (official, off_err) = read_reg_value(OFFICIAL_VALUE_NAME);
    let (exp_target, exp_args, _) = expected_parts(minimized, autostart_broadcast);
    let expected = expected_command(minimized, autostart_broadcast);

    let lnk = shortcut_path(folder);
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

    let method = match (command.is_some(), sc_exists) {
        (true, true) => Some("both".into()),
        (true, false) => Some("registry".into()),
        (false, true) => Some("startup_folder".into()),
        (false, false) => None,
    };

    AutostartStatus {
        supported: true,
        enabled: command.is_some() || sc_exists,
        method,
        command,
        expected,
        matches_current: reg_matches || sc_matches,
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
    Ok(command)
}

pub fn disable() -> Result<bool, AutostartError> {
    let mut removed = false;
    let mut reg_err: Option<AutostartError> = None;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    match hkcu.open_subkey_with_flags(RUN_SUBKEY, KEY_SET_VALUE) {
        Ok(key) => match key.delete_value(VALUE_NAME) {
            Ok(()) => removed = true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                reg_err = Some(AutostartError {
                    permission_denied: e.kind() == std::io::ErrorKind::PermissionDenied
                        || e.raw_os_error() == Some(5),
                    message: e.to_string(),
                });
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            if read_reg_value(VALUE_NAME).0.is_some() {
                reg_err = Some(AutostartError {
                    permission_denied: e.kind() == std::io::ErrorKind::PermissionDenied
                        || e.raw_os_error() == Some(5),
                    message: e.to_string(),
                });
            }
        }
    }
    if remove_startup_shortcut(None) {
        removed = true;
    }
    if let Some(err) = reg_err {
        return Err(err);
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_folder_shortcut_roundtrip() {
        let dir = std::env::temp_dir().join(format!("lumasync_rs_lnk_灵驹_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let lnk = create_startup_shortcut(true, true, Some(&dir)).expect("create lnk");
        assert!(lnk.is_file());
        let st = status(true, true, Some(&dir));
        assert!(st.shortcut_exists);
        assert!(st.enabled);
        assert!(st.matches_current, "expected={} sc={:?}", st.expected, st.shortcut_command);
        assert!(remove_startup_shortcut(Some(&dir)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
