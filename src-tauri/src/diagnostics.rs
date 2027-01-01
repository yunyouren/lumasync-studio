//! On-demand diagnostics and bounded, application-owned history.
use crate::settings::{app_root, settings_path, AppSettings};
use crate::{autostart, tray_ready, AppState, BroadcastStatus};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use tauri::{AppHandle, Manager};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const BUILD: &str = env!("STUDIO_BUILD");
const LOG_BYTES: u64 = 512 * 1024;
static LOG_LOCK: Mutex<()> = Mutex::new(());

pub fn log(msg: &str, error: bool) {
    let _guard = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ = append(&app_root(), msg, error);
}

fn append(root: &Path, msg: &str, error: bool) -> std::io::Result<()> {
    let path = root.join("studio_startup.log");
    let kind = if error { "ERROR" } else { "INFO" };
    let clean = msg
        .chars()
        .take(1024)
        .collect::<String>()
        .replace(['\r', '\n'], " ");
    let line = format!("[{}] [{kind}] {clean}\n", chrono::Local::now().to_rfc3339());
    if path
        .metadata()
        .is_ok_and(|m| m.len() + line.len() as u64 > LOG_BYTES)
    {
        std::fs::rename(&path, root.join("studio_startup.log.1"))?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
}

fn last_error(root: &Path) -> Option<String> {
    ["studio_startup.log", "studio_startup.log.1"]
        .iter()
        .find_map(|name| {
            let mut text = String::new();
            std::fs::File::open(root.join(name))
                .ok()?
                .take(LOG_BYTES)
                .read_to_string(&mut text)
                .ok()?;
            text.lines()
                .rev()
                .find(|s| s.contains("] [ERROR] "))
                .map(|s| s.replace(" [ERROR]", ""))
        })
}

// Only weather_<10 hex digits>.json belongs to this cache. Never walk WebView
// storage, deleted profiles, user images, plugins or old executable backups.
pub fn trim_weather(dir: &Path) {
    let mut files = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|item| {
            let name = item.file_name();
            let key = name
                .to_str()?
                .strip_prefix("weather_")?
                .strip_suffix(".json")?;
            if key.len() != 10 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let meta = item.metadata().ok()?;
            meta.is_file().then(|| {
                (
                    meta.modified().unwrap_or(std::time::UNIX_EPOCH),
                    meta.len(),
                    item.path(),
                )
            })
        })
        .collect::<Vec<_>>();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    let mut kept = 0;
    let mut bytes = 0;
    for (_, size, path) in files {
        if kept >= 32 || size > 2 * 1024 * 1024 - bytes {
            let _ = std::fs::remove_file(path);
        } else {
            bytes += size;
            kept += 1;
        }
    }
}

pub fn report(app: Option<&AppHandle>, detailed: bool) -> Value {
    let state = app.map(|a| a.state::<AppState>());
    let settings = state
        .as_ref()
        .map(|s| s.current_settings())
        .unwrap_or_else(|| AppSettings::load_from(&settings_path()));
    let status = state
        .as_ref()
        .map(|s| s.broadcast_status.lock().unwrap().clone())
        .unwrap_or_else(BroadcastStatus::default);
    let window = app.and_then(|a| a.get_webview_window("main"));
    let visible = window
        .as_ref()
        .is_some_and(|w| w.is_visible().unwrap_or(false));
    let minimized = window
        .as_ref()
        .is_some_and(|w| w.is_minimized().unwrap_or(false));
    let api_port = state
        .as_ref()
        .and_then(|s| s.api_server.lock().ok()?.as_ref().map(|srv| srv.bound_port));
    let mut out = json!({
        "running": app.is_some(),
        "pid": app.map(|_| std::process::id()),
        "version": VERSION, "build": BUILD,
        "exe": std::env::current_exe().ok(),
        "portable": crate::portable::is_portable(),
        "profile": settings.last_profile,
        "configured_port": settings.port,
        "visible": visible, "minimized": minimized,
        "editor_dirty": state.as_ref().is_some_and(|s| s.editor_dirty.load(Ordering::SeqCst)),
        "tray_ready": app.is_some_and(tray_ready),
        "api_port": api_port, "status": status,
        "ai_sources": state.as_ref().map(|s| s.ctx.work.ai.lock().unwrap().sources()),
        "ai_visible_sessions": state.as_ref().map(|s| s.ctx.work.card(true, 3, false).rows.len()),
        "gpu_source": state.as_ref().and_then(|s| s.ctx.system.gpu_source()),
        "time": chrono::Local::now().to_rfc3339(),
    });
    if detailed {
        if let Some(events) = app.and_then(|a| a.try_state::<crate::power_events::Notifications>()) {
            let (display, sleep) = events.registered();
            out["power"] = json!({"display_registered":display, "sleep_registered":sleep,
                "display_state":crate::power_events::display_state(), "follow_display":settings.follow_display});
        }
        if let Some(menu) = app.and_then(|a| a.try_state::<crate::PlaybackMenu>()) {
            out["menu"] = json!({
                "toggle": menu.toggle.text().ok(),
                "lock": menu.lock.text().ok(),
                "can_lock": menu.lock.is_enabled().ok()
            });
        }
        let startup =
            autostart::status(settings.start_minimized, settings.autostart_broadcast, None);
        out["autostart"] = json!({
            "enabled": startup.enabled, "method": startup.method,
            "disabled_by_windows": startup.disabled_by_windows,
            "matches_current": startup.matches_current, "error": startup.error,
            "other_install": startup.other_install, "can_rebind": startup.can_rebind
        });
        out["data_dir"] = json!(app_root());
        out["last_error"] = json!(last_error(&app_root()));
        out["api_enabled"] = json!(settings.local_api_enabled);
        out["api_configured_port"] = json!(settings.local_api_port);
        out["window"] = window
            .and_then(|w| {
                let pos = w.outer_position().ok()?;
                let size = w.inner_size().ok()?;
                Some(
                    json!({"x": pos.x, "y": pos.y, "width": size.width, "height": size.height,
                         "maximized": w.is_maximized().ok()}),
                )
            })
            .unwrap_or(Value::Null);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_history_preserves_unrelated_files_and_records_only_errors() {
        let root = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("history-test-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        append(&root, "OK", false).unwrap();
        assert_eq!(last_error(&root), None);
        append(&root, "test problem", true).unwrap();
        let path = root.join("studio_startup.log");
        for _ in 0..530 {
            append(&root, &"A".repeat(1024), false).unwrap();
        }
        assert!(last_error(&root).unwrap().contains("test problem"));
        assert!(path.metadata().unwrap().len() <= LOG_BYTES);
        assert!(root.join("studio_startup.log.1").metadata().unwrap().len() <= LOG_BYTES);
        for i in 0..40 {
            std::fs::write(root.join(format!("weather_{i:010x}.json")), "{}").unwrap();
        }
        let keep = root.join("weather_personal.json");
        std::fs::write(&keep, "{}").unwrap();
        trim_weather(&root);
        assert!(keep.is_file());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 35);
        std::fs::remove_dir_all(root).unwrap();
    }
}
