#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod broadcaster;
mod canvas;
mod local_api;
mod power_guard;
mod programs;
mod protocol;
mod settings;
mod telemetry;
mod theme;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use broadcaster::{spawn_broadcaster, BroadcastCmd, BroadcastHandle, BroadcastStatus};
use canvas::{render_error_card, render_notification_card};
use local_api::{start_api_server, ApiCommand, ApiServerHandle};
use programs::{builtin_schemas, ProgramSchema, RenderContext};
use protocol::{list_ports, LumasyncScreen, PortInfo};
use serde::Serialize;
use serde_json::{json, Value};
use settings::{
    app_root, list_profile_stems, settings_path, user_plugins_dir, AppSettings, Profile,
    ProfilePage,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::image::Image as TauriImage;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use theme::{theme_catalog, ScreenTheme, ThemeMeta};

#[derive(Default)]
struct PreviewCache {
    revision: u32,
    key: Option<programs::FrameKey>,
    pixels: Vec<u8>,
}

struct AppState {
    editor_asleep: AtomicBool,
    preview: Mutex<PreviewCache>,
    settings: Arc<Mutex<AppSettings>>,
    profile: Arc<Mutex<Profile>>,
    profile_stem: Arc<Mutex<String>>,
    ctx: Arc<RenderContext>,
    broadcast: Arc<Mutex<Option<BroadcastHandle>>>,
    broadcast_status: Arc<Mutex<BroadcastStatus>>,
    api_server: Arc<Mutex<Option<ApiServerHandle>>>,
    quit_requested: Arc<AtomicBool>,
}

#[cfg(windows)]
fn acquire_single_instance() -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::core::w;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    let handle = unsafe { CreateMutexW(None, false, w!("Local\\LumasyncStudio.SingleInstance")) }.ok()?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return None;
    }
    Some(handle)
}

#[cfg(not(windows))]
fn acquire_single_instance() -> Option<()> {
    Some(())
}

impl AppState {
    fn current_settings(&self) -> AppSettings {
        self.settings.lock().map(|g| g.clone()).unwrap_or_default()
    }

    fn current_profile(&self) -> Profile {
        self.profile.lock().map(|g| g.clone()).unwrap_or_default()
    }

    fn current_theme(&self) -> ScreenTheme {
        let s = self.current_settings();
        ScreenTheme::from_id(&s.theme, &s.wallpaper_path)
    }

    fn start_broadcast_inner(&self, explicit_port: Option<String>) {
        let mut guard = self.broadcast.lock().unwrap();
        if guard.is_some() {
            return;
        }
        let prof = self.current_profile();
        let set = self.current_settings();
        let port = explicit_port.or_else(|| {
            if set.port.trim().is_empty() {
                None
            } else {
                Some(set.port.clone())
            }
        });
        let handle = spawn_broadcaster(
            prof,
            set,
            Arc::clone(&self.ctx),
            port,
            Arc::clone(&self.broadcast_status),
        );
        *guard = Some(handle);
    }

    fn stop_broadcast_inner(&self) {
        let handle = self.broadcast.lock().unwrap().take();
        if let Some(h) = handle {
            h.stop();
        }
    }

    fn restart_api(&self) {
        let old = self.api_server.lock().unwrap().take();
        if let Some(srv) = old {
            srv.stop();
        }
        let s = self.current_settings();
        if !s.local_api_enabled {
            return;
        }
        let bcast = Arc::clone(&self.broadcast);
        let bstatus = Arc::clone(&self.broadcast_status);
        let settings_ref = Arc::clone(&self.settings);
        let profile_ref = Arc::clone(&self.profile);
        let ctx_ref = Arc::clone(&self.ctx);
        let on_cmd = move |cmd: ApiCommand| match cmd {
            ApiCommand::Notify {
                title,
                body,
                badge,
                accent,
                duration,
            } => {
                if let Some(ref h) = *bcast.lock().unwrap() {
                    h.send(BroadcastCmd::Notify {
                        title,
                        body,
                        badge,
                        accent,
                        duration_sec: duration,
                    });
                }
            }
            ApiCommand::PushImage { image, duration } => {
                if let Some(ref h) = *bcast.lock().unwrap() {
                    h.send(BroadcastCmd::PushImage {
                        image,
                        duration_sec: duration,
                    });
                }
            }
            ApiCommand::SetBrightness(val) => {
                if let Ok(mut p) = profile_ref.lock() {
                    p.brightness = val;
                }
                if let Some(ref h) = *bcast.lock().unwrap() {
                    h.send(BroadcastCmd::SetBrightness(val));
                }
            }
            ApiCommand::Page { action, index } => {
                if let Some(ref h) = *bcast.lock().unwrap() {
                    match action.as_str() {
                        "next" => h.send(BroadcastCmd::NextPage),
                        "prev" => h.send(BroadcastCmd::PrevPage),
                        "lock" => h.send(BroadcastCmd::SetLock(true)),
                        "unlock" => h.send(BroadcastCmd::SetLock(false)),
                        "toggle_lock" => {
                            let cur = bstatus.lock().map(|g| g.locked).unwrap_or(false);
                            h.send(BroadcastCmd::SetLock(!cur));
                        }
                        "select" => {
                            if let Some(i) = index {
                                h.send(BroadcastCmd::SelectPage(i));
                            }
                        }
                        _ => {}
                    }
                }
            }
            ApiCommand::Broadcast(action) => match action.as_str() {
                "start" => {
                    let mut g = bcast.lock().unwrap();
                    if g.is_none() {
                        let p = profile_ref.lock().unwrap().clone();
                        let st = settings_ref.lock().unwrap().clone();
                        let port = if st.port.trim().is_empty() {
                            None
                        } else {
                            Some(st.port.clone())
                        };
                        *g = Some(spawn_broadcaster(
                            p,
                            st,
                            Arc::clone(&ctx_ref),
                            port,
                            Arc::clone(&bstatus),
                        ));
                    }
                }
                "stop" => {
                    let h = bcast.lock().unwrap().take();
                    if let Some(handle) = h {
                        handle.stop();
                    }
                }
                "toggle" => {
                    let h = bcast.lock().unwrap().take();
                    if let Some(handle) = h {
                        handle.stop();
                    } else {
                        let p = profile_ref.lock().unwrap().clone();
                        let st = settings_ref.lock().unwrap().clone();
                        let port = if st.port.trim().is_empty() {
                            None
                        } else {
                            Some(st.port.clone())
                        };
                        *bcast.lock().unwrap() = Some(spawn_broadcaster(
                            p,
                            st,
                            Arc::clone(&ctx_ref),
                            port,
                            Arc::clone(&bstatus),
                        ));
                    }
                }
                _ => {}
            },
        };
        if let Ok(srv) = start_api_server(s.local_api_port, Arc::clone(&self.broadcast_status), on_cmd) {
            *self.api_server.lock().unwrap() = Some(srv);
        }
    }
}

#[derive(Serialize)]
struct BootstrapPayload {
    schemas: Vec<ProgramSchema>,
    themes: Vec<ThemeMeta>,
    profiles: Vec<String>,
    profile_stem: String,
    profile: Profile,
    settings: AppSettings,
    ports: Vec<PortInfo>,
    autostart: autostart::AutostartStatus,
    status: BroadcastStatus,
    api_port: Option<u16>,
    app_root: String,
}

#[derive(Serialize)]
struct PreviewPayload {
    data_url: Option<String>,
    revision: u32,
    accent: String,
    refresh_ms: u64,
}

#[cfg(windows)]
fn apply_dark_titlebar(window: &tauri::WebviewWindow) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
    if let Ok(hwnd_raw) = window.hwnd() {
        let dark: i32 = 1;
        unsafe {
            let _ = DwmSetWindowAttribute(
                HWND(hwnd_raw.0),
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const _ as *const _,
                std::mem::size_of::<i32>() as u32,
            );
        }
    }
}

fn webview_data_dir() -> std::path::PathBuf {
    let preferred = app_root().join("cache").join("webview");
    if std::fs::create_dir_all(&preferred).is_ok() {
        return preferred;
    }
    let fallback = std::env::temp_dir().join("LumasyncStudioWebView");
    let _ = std::fs::create_dir_all(&fallback);
    fallback
}

fn log_startup_error(msg: &str) {
    let path = app_root().join("studio_startup.log");
    let line = format!("[{}] {msg}\n", chrono::Local::now().to_rfc3339());
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

#[cfg(windows)]
fn show_error_dialog(title: &str, message: &str) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    extern "system" {
        fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, utype: u32) -> i32;
    }
    let t: Vec<u16> = OsStr::new(title).encode_wide().chain(Some(0)).collect();
    let m: Vec<u16> = OsStr::new(message).encode_wide().chain(Some(0)).collect();
    unsafe {
        MessageBoxW(0, m.as_ptr(), t.as_ptr(), 0x10); // MB_ICONERROR
    }
}

#[cfg(not(windows))]
fn show_error_dialog(_title: &str, _message: &str) {}

#[cfg(test)]
const SHOW_EVENT: windows::core::PCWSTR = windows::core::w!("Local\\LumasyncStudio.ShowWindow.Test");
#[cfg(not(test))]
const SHOW_EVENT: windows::core::PCWSTR = windows::core::w!("Local\\LumasyncStudio.ShowWindow");

// Open only an existing listener. Older releases hold the mutex without an event.
fn wake_running_instance() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};
    for _ in 0..10 {
        if let Ok(event) = unsafe { OpenEventW(EVENT_MODIFY_STATE, false, SHOW_EVENT) } {
            unsafe {
                let sent = SetEvent(event).is_ok();
                let _ = CloseHandle(event);
                return sent;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

// Auto-reset queues launches while Tauri is starting.
fn wake_event() -> windows::core::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::FromRawHandle;
    use windows::Win32::System::Threading::CreateEventW;
    unsafe {
        let event = CreateEventW(None, false, false, SHOW_EVENT)?;
        Ok(std::os::windows::io::OwnedHandle::from_raw_handle(event.0))
    }
}

#[cfg(test)]
#[test]
fn second_launch_signals_once_without_polling() {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::WaitForSingleObject;
    let event = wake_event().unwrap();
    let handle = HANDLE(event.as_raw_handle());
    assert!(wake_running_instance());
    assert_eq!(unsafe { WaitForSingleObject(handle, 100) }, WAIT_OBJECT_0);
    assert_eq!(unsafe { WaitForSingleObject(handle, 0) }, WAIT_TIMEOUT);
}

fn listen_for_launch(app: AppHandle, event: std::os::windows::io::OwnedHandle) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{WaitForSingleObject, INFINITE};
    std::thread::spawn(move || {
        let handle = HANDLE(event.as_raw_handle());
        while unsafe { WaitForSingleObject(handle, INFINITE) } == WAIT_OBJECT_0 {
            let ui = app.clone();
            if app.run_on_main_thread(move || {
                if !ui.state::<AppState>().quit_requested.load(Ordering::SeqCst) {
                    let _ = show_or_create_main_window(&ui);
                }
            }).is_err() { break; }
        }
    });
}

fn set_editor_sleep(win: &tauri::WebviewWindow, asleep: bool) {
    use webview2_com::{Microsoft::Web::WebView2::Win32::ICoreWebView2_3, TrySuspendCompletedHandler};
    use windows_core::Interface;
    // Keep the native taskbar button and unsaved DOM. Only the editor sleeps.
    let result = win.with_webview(move |view| unsafe {
        let controller = view.controller();
        let core = controller.CoreWebView2().and_then(|v| v.cast::<ICoreWebView2_3>());
        if asleep {
            if controller.SetIsVisible(false).is_ok() {
                if let Ok(core) = core {
                    let done = TrySuspendCompletedHandler::create(Box::new(|result, suspended| {
                        if result.is_err() || !suspended {
                            log_startup_error("编辑器未能挂起，已隐藏预览");
                        }
                        Ok(())
                    }));
                    if let Err(e) = core.TrySuspend(&done) {
                        log_startup_error(&format!("挂起 WebView2 失败：{e}"));
                    }
                }
            }
        } else {
            if let Ok(core) = core { let _ = core.Resume(); }
            let _ = controller.SetIsVisible(true);
        }
    });
    if let Err(e) = result { log_startup_error(&format!("切换编辑器状态失败：{e}")); }
}

fn tray_ready(app: &AppHandle) -> bool {
    // NIM_MODIFY fails if Explorer no longer has the notification icon.
    app.tray_by_id("studio").is_some_and(|tray| {
        let _ = tray.set_visible(true);
        tray.set_tooltip(Some("Lumasync Studio · 单击打开主窗口")).is_ok()
    })
}

#[tauri::command]
fn quit_studio(app: AppHandle) {
    let st = app.state::<AppState>();
    if st.quit_requested.swap(true, Ordering::SeqCst) { return; }
    st.stop_broadcast_inner();
    let api = st.api_server.lock().unwrap().take();
    if let Some(srv) = api { srv.stop(); }
    app.exit(0);
}

fn show_or_create_main_window(app: &AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        #[cfg(windows)]
        apply_dark_titlebar(&win);
        return Ok(());
    }
    let data_dir = webview_data_dir();
    let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("Lumasync Studio — 小屏内容工坊")
        .data_directory(data_dir)
        .background_color(tauri::window::Color(11, 13, 18, 255))
        .inner_size(1380.0, 840.0)
        .min_inner_size(1120.0, 700.0)
        .center()
        .visible(true);
    match builder.build() {
        Ok(win) => {
            #[cfg(windows)]
            apply_dark_titlebar(&win);
            let _ = win.show();
            let _ = win.set_focus();
            Ok(())
        }
        Err(e) => {
            let msg = format!("创建主窗口失败：{e}");
            log_startup_error(&msg);
            show_error_dialog("Lumasync Studio 启动失败", &msg);
            Err(msg)
        }
    }
}

// ---------------------------------------------------------------------------
// Tauri IPC commands
// ---------------------------------------------------------------------------

#[tauri::command]
fn get_bootstrap(state: tauri::State<'_, AppState>) -> BootstrapPayload {
    let s = state.current_settings();
    let p = state.current_profile();
    let stem = state.profile_stem.lock().unwrap().clone();
    let api_port = state.api_server.lock().unwrap().as_ref().map(|a| a.bound_port);
    let bstatus = state.broadcast_status.lock().unwrap().clone();
    BootstrapPayload {
        schemas: state.ctx.all_schemas(),
        themes: theme_catalog(),
        profiles: list_profile_stems(),
        profile_stem: stem,
        profile: p,
        autostart: autostart::status(s.start_minimized, s.autostart_broadcast, None),
        settings: s,
        ports: list_ports(),
        status: bstatus,
        api_port,
        app_root: app_root().to_string_lossy().to_string(),
    }
}

#[tauri::command]
fn get_preview_frame(state: tauri::State<'_, AppState>, page: ProfilePage, revision: Option<u32>) -> PreviewPayload {
    let theme = state.current_theme();
    let mut cache = state.preview.lock().unwrap();
    let key = state.ctx.frame_key(&page, &theme);
    let synced = revision == Some(cache.revision) && !cache.pixels.is_empty();
    let mut data_url = None;
    if !synced || key.is_none() || cache.key != key {
        let canvas = state.ctx.render_page(&page, &theme);
        if !synced || cache.pixels != canvas.pixmap.data() {
            data_url = Some(format!("data:image/png;base64,{}", B64.encode(canvas.to_png_bytes())));
            cache.revision = cache.revision.wrapping_add(1);
            cache.pixels = canvas.pixmap.take();
        }
        cache.key = key;
    }
    let accent = theme::hex_of(theme.accent_primary);
    let refresh_ms = (state.ctx.refresh_interval_for(&page.program) * 1000.0).clamp(35.0, 1500.0) as u64;
    PreviewPayload {
        data_url,
        revision: cache.revision,
        accent,
        refresh_ms,
    }
}

#[tauri::command]
fn get_page_thumbnails(state: tauri::State<'_, AppState>, pages: Vec<ProfilePage>) -> Vec<String> {
    let theme = state.current_theme();
    pages
        .iter()
        .map(|pg| {
            let png = state.ctx.render_page(pg, &theme).to_png_1x();
            format!("data:image/png;base64,{}", B64.encode(png))
        })
        .collect()
}

#[tauri::command]
fn get_live_status(state: tauri::State<'_, AppState>) -> BroadcastStatus {
    state.broadcast_status.lock().unwrap().clone()
}

#[tauri::command]
fn load_profile_cmd(state: tauri::State<'_, AppState>, stem: String) -> Result<Profile, String> {
    let p = Profile::load(&stem)?;
    *state.profile.lock().unwrap() = p.clone();
    *state.profile_stem.lock().unwrap() = stem.clone();
    {
        let mut s = state.settings.lock().unwrap();
        s.last_profile = stem;
        let _ = s.save_to(&settings_path());
    }
    if let Some(ref h) = *state.broadcast.lock().unwrap() {
        h.send(BroadcastCmd::UpdateProfile(p.clone()));
    }
    Ok(p)
}

#[tauri::command]
fn save_profile_cmd(
    state: tauri::State<'_, AppState>,
    stem: String,
    profile: Profile,
) -> Result<Vec<String>, String> {
    let clean = profile.save(&stem)?;
    *state.profile.lock().unwrap() = clean.clone();
    *state.profile_stem.lock().unwrap() = stem.clone();
    {
        let mut s = state.settings.lock().unwrap();
        s.last_profile = stem;
        let _ = s.save_to(&settings_path());
    }
    if let Some(ref h) = *state.broadcast.lock().unwrap() {
        h.send(BroadcastCmd::UpdateProfile(clean));
    }
    Ok(list_profile_stems())
}

#[tauri::command]
fn update_profile_live(state: tauri::State<'_, AppState>, profile: Profile) {
    let clean = profile.normalize();
    *state.profile.lock().unwrap() = clean.clone();
    if let Some(ref h) = *state.broadcast.lock().unwrap() {
        h.send(BroadcastCmd::UpdateProfile(clean));
    }
}

#[tauri::command]
fn start_broadcast(state: tauri::State<'_, AppState>, port: Option<String>) {
    state.start_broadcast_inner(port);
}

#[tauri::command]
fn stop_broadcast(state: tauri::State<'_, AppState>) {
    state.stop_broadcast_inner();
}

#[tauri::command]
fn set_brightness(state: tauri::State<'_, AppState>, value: u8) {
    let v = value.min(100);
    if let Ok(mut p) = state.profile.lock() {
        p.brightness = v;
    }
    if let Some(ref h) = *state.broadcast.lock().unwrap() {
        h.send(BroadcastCmd::SetBrightness(v));
    }
}

#[tauri::command]
fn push_page_once(
    state: tauri::State<'_, AppState>,
    page: ProfilePage,
    brightness: u8,
    port: Option<String>,
) -> Result<String, String> {
    if state.broadcast.lock().unwrap().is_some() {
        return Err("轮播中无法执行单页推送，请先停止轮播。".into());
    }
    let theme = state.current_theme();
    let rgb = state.ctx.render_page(&page, &theme).to_rgb888();
    let mut screen = LumasyncScreen::open(port.as_deref())?;
    let fw = screen.handshake()?;
    screen.set_brightness(brightness.min(100))?;
    screen.clear()?;
    screen.push_rgb888(&rgb)?;
    Ok(format!("已发送到 {} ({fw})", screen.port_name))
}

#[tauri::command]
fn push_poster_once(
    state: tauri::State<'_, AppState>,
    brightness: u8,
    port: Option<String>,
) -> Result<String, String> {
    if state.broadcast.lock().unwrap().is_some() {
        return Err("轮播中请先停止轮播，再恢复演示海报。".into());
    }
    let poster_path = app_root().join("demo_poster.png");
    let img = image::open(&poster_path)
        .map_err(|e| format!("读取海报失败 {}: {e}", poster_path.display()))?
        .to_rgba8();
    let mut cv = canvas::Canvas2x::new(Arc::clone(&state.ctx.fonts));
    cv.blit_rgba_cover(&img, 0.0, 0.0, 428.0, 140.0, 0.0);
    let rgb = cv.to_rgb888();
    let mut screen = LumasyncScreen::open(port.as_deref())?;
    let fw = screen.handshake()?;
    screen.set_brightness(brightness.min(100))?;
    screen.clear()?;
    screen.push_rgb888(&rgb)?;
    Ok(format!("已恢复演示海报 ({} · {fw})", screen.port_name))
}

#[tauri::command]
fn nav_page(state: tauri::State<'_, AppState>, direction: String) {
    if let Some(ref h) = *state.broadcast.lock().unwrap() {
        if direction == "prev" {
            h.send(BroadcastCmd::PrevPage);
        } else {
            h.send(BroadcastCmd::NextPage);
        }
    }
}

#[tauri::command]
fn set_page_lock(state: tauri::State<'_, AppState>, locked: bool) {
    if let Some(ref h) = *state.broadcast.lock().unwrap() {
        h.send(BroadcastCmd::SetLock(locked));
    }
    if let Ok(mut g) = state.broadcast_status.lock() {
        g.locked = locked;
    }
}

#[tauri::command]
fn focus_action(state: tauri::State<'_, AppState>, page: ProfilePage, action: String) {
    state.ctx.focus_action(&page, &action);
    if let Some(ref h) = *state.broadcast.lock().unwrap() {
        h.send(BroadcastCmd::ProgramAction {
            page_id: page.id,
            action,
        });
    }
}

#[tauri::command]
fn send_test_notify(state: tauri::State<'_, AppState>) -> Result<(), String> {
    if let Some(ref h) = *state.broadcast.lock().unwrap() {
        h.send(BroadcastCmd::Notify {
            title: "Lumasync Studio v3".into(),
            body: "Rust + Tauri 通知插播测试成功！".into(),
            badge: "TEST".into(),
            accent: "#38d9ff".into(),
            duration_sec: 5.0,
        });
        Ok(())
    } else {
        Err("请先点击「开始轮播到小屏」后再测试通知插播。".into())
    }
}

#[tauri::command]
fn list_ports_cmd() -> Vec<PortInfo> {
    list_ports()
}

#[tauri::command]
fn rescan_plugins(state: tauri::State<'_, AppState>) -> Value {
    let (ext_count, errors) = state.ctx.rescan_external_plugins();
    let schemas = state.ctx.all_schemas();
    json!({
        "schemas": schemas,
        "external_count": ext_count,
        "errors": errors
    })
}

#[tauri::command]
fn save_app_settings_cmd(
    state: tauri::State<'_, AppState>,
    settings: AppSettings,
) -> Result<Value, String> {
    let old = state.current_settings();
    let saved = settings.save_to(&settings_path())?;
    let autostart_update_error = if old.start_minimized != saved.start_minimized
        || old.autostart_broadcast != saved.autostart_broadcast
    {
        let was_enabled = autostart::status(old.start_minimized, old.autostart_broadcast, None).enabled;
        if was_enabled {
            autostart::refresh_existing(saved.start_minimized, saved.autostart_broadcast)
                .err()
                .map(|e| e.message)
        } else {
            None
        }
    } else {
        None
    };
    state.ctx.set_clock_font(&saved.clock_font);
    *state.settings.lock().unwrap() = saved.clone();
    if old.local_api_enabled != saved.local_api_enabled || old.local_api_port != saved.local_api_port
    {
        state.restart_api();
    }
    if let Some(ref h) = *state.broadcast.lock().unwrap() {
        h.send(BroadcastCmd::UpdateSettings(saved.clone()));
    }
    let api_port = state.api_server.lock().unwrap().as_ref().map(|a| a.bound_port);
    Ok(json!({
        "settings": saved,
        "api_port": api_port,
        "autostart": autostart::status(saved.start_minimized, saved.autostart_broadcast, None),
        "autostart_update_error": autostart_update_error
    }))
}

#[tauri::command]
fn get_autostart_status(state: tauri::State<'_, AppState>) -> autostart::AutostartStatus {
    let s = state.current_settings();
    autostart::status(s.start_minimized, s.autostart_broadcast, None)
}

#[tauri::command]
fn set_autostart(
    state: tauri::State<'_, AppState>,
    enabled: bool,
    method: Option<String>,
) -> Result<autostart::AutostartStatus, autostart::AutostartError> {
    let s = state.current_settings();
    if enabled {
        let m = method.unwrap_or_else(|| "registry".into());
        autostart::enable(s.start_minimized, s.autostart_broadcast, &m).inspect_err(|e| {
            log_startup_error(&format!("自启登记失败：{}", e.message));
        })?;
    } else {
        autostart::disable()?;
    }
    let status = autostart::status(s.start_minimized, s.autostart_broadcast, None);
    if enabled && (status.disabled_by_windows || !status.matches_current) {
        let message = if status.disabled_by_windows {
            "Windows 已禁用启动项，请在任务管理器的「启动应用」中启用 Lumasync Studio"
        } else {
            "自启登记未通过验证，请检查启动路径和参数"
        };
        log_startup_error(message);
        return Err(autostart::AutostartError { permission_denied: false, message: message.into() });
    }
    Ok(status)
}

#[tauri::command]
fn open_plugin_dir() -> Result<(), String> {
    let dir = user_plugins_dir();
    let _ = std::fs::create_dir_all(&dir);
    std::process::Command::new("explorer.exe")
        .arg(dir)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn open_startup_folder() -> Result<(), String> {
    let dir = autostart::startup_folder();
    let _ = std::fs::create_dir_all(&dir);
    std::process::Command::new("explorer.exe")
        .arg(dir)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn prepare_drag_shortcut(state: tauri::State<'_, AppState>) -> Result<String, String> {
    let s = state.current_settings();
    let root = app_root();
    let lnk = autostart::create_local_shortcut(s.start_minimized, s.autostart_broadcast, &root)
        .map_err(|e| e.message)?;
    let startup = autostart::startup_folder();
    let _ = std::fs::create_dir_all(&startup);
    let _ = std::process::Command::new("explorer.exe")
        .arg(format!("/select,{}", lnk.display()))
        .spawn();
    let _ = std::process::Command::new("explorer.exe").arg(&startup).spawn();
    Ok(format!("已生成 {}，拖入已打开的启动文件夹即可", lnk.file_name().unwrap_or_default().to_string_lossy()))
}

#[tauri::command]
fn pick_file(title: Option<String>) -> Option<String> {
    let mut dlg = rfd::FileDialog::new();
    if let Some(t) = title {
        dlg = dlg.set_title(&t);
    }
    dlg.pick_file().map(|p| p.to_string_lossy().to_string())
}

#[tauri::command]
fn pick_folder(title: Option<String>) -> Option<String> {
    let mut dlg = rfd::FileDialog::new();
    if let Some(t) = title {
        dlg = dlg.set_title(&t);
    }
    dlg.pick_folder().map(|p| p.to_string_lossy().to_string())
}

// ---------------------------------------------------------------------------
// Headless selftest
// ---------------------------------------------------------------------------

fn run_selftest() -> i32 {
    let ctx = RenderContext::new("sans".into());
    let theme = ScreenTheme::from_id("industrial", "");
    let mut checks = Vec::new();
    let mut all_ok = true;

    for schema in builtin_schemas() {
        let mut settings = serde_json::Map::new();
        for f in &schema.fields {
            settings.insert(f.key.clone(), f.default.clone());
        }
        let page = ProfilePage {
            id: format!("st_{}", schema.type_id),
            name: schema.name.clone(),
            program: schema.type_id.clone(),
            duration: 8.0,
            enabled: true,
            settings,
        };
        let t0 = std::time::Instant::now();
        let rgb = ctx.render_page(&page, &theme).to_rgb888();
        let ok = rgb.len() == 428 * 140 * 3;
        if !ok {
            all_ok = false;
        }
        checks.push(json!({
            "type_id": schema.type_id,
            "name": schema.name,
            "ok": ok,
            "size": [428, 140],
            "render_ms": (t0.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0
        }));
    }

    let err_ok = render_error_card(Arc::clone(&ctx.fonts), &theme, "测试错误信息", "错误卡")
        .to_rgb888()
        .len()
        == 428 * 140 * 3;
    let notify_ok = render_notification_card(
        Arc::clone(&ctx.fonts),
        &theme,
        "构建完成",
        "Rust + Tauri v2 自检通过",
        "BUILD",
        "#3ee6a8",
    )
    .to_rgb888()
    .len()
        == 428 * 140 * 3;
    let s = AppSettings::default();
    let pg = power_guard::compute_screen_policy(100, &s, &chrono::Local::now(), Some(true), Some(0.0));
    let power_ok = pg == (true, 0);
    let ok = all_ok && err_ok && notify_ok && power_ok;

    let report = json!({
        "ok": ok,
        "engine": "rust-tauri-v2",
        "version": "3.0.0",
        "root": app_root().to_string_lossy(),
        "program_count": checks.len(),
        "profiles": list_profile_stems(),
        "error_card_ok": err_ok,
        "notify_card_ok": notify_ok,
        "power_guard_ok": power_ok,
        "autostart": autostart::status(true, true, None),
        "render_checks": checks,
        "time": chrono::Local::now().to_rfc3339()
    });
    let out_path = app_root().join("studio_selftest.json");
    let _ = std::fs::write(out_path, serde_json::to_string_pretty(&report).unwrap());
    if ok { 0 } else { 1 }
}

fn load_tray_icon() -> TauriImage<'static> {
    let bytes = include_bytes!("../icons/32x32.png");
    let img = image::load_from_memory(bytes).expect("tray icon decode").to_rgba8();
    let (w, h) = img.dimensions();
    TauriImage::new_owned(img.into_raw(), w, h)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--selftest") {
        std::process::exit(run_selftest());
    }
    let start_minimized = args.iter().any(|a| a == "--minimized");
    let _single_instance = match acquire_single_instance() {
        Some(handle) => handle,
        None => {
            if start_minimized || args.iter().any(|a| a == "--autostart-broadcast") { return; }
            if wake_running_instance() { return; }
            show_error_dialog("Lumasync Studio 已运行", "正在运行的版本未响应。请退出旧版，再打开新版。");
            #[cfg(not(windows))]
            eprintln!("Lumasync Studio 已在运行");
            return;
        }
    };
    let wake = wake_event();
    let autostart_broadcast = args.iter().any(|a| a == "--autostart-broadcast");
    log_startup_error(&format!("启动：托盘={start_minimized} 自动轮播={autostart_broadcast}"));
    let profile_arg = args
        .windows(2)
        .find(|w| w[0] == "--profile")
        .map(|w| w[1].clone());

    let loaded_settings = AppSettings::load_from(&settings_path());
    let initial_stem = profile_arg.unwrap_or_else(|| loaded_settings.last_profile.clone());
    let initial_profile = Profile::load(&initial_stem)
        .or_else(|_| Profile::load("default"))
        .unwrap_or_default();

    let ctx = RenderContext::new(loaded_settings.clock_font.clone());
    let broadcast_status = Arc::new(Mutex::new(BroadcastStatus {
        brightness: initial_profile.brightness,
        message: "待机 · 串口未占用".into(),
        ..Default::default()
    }));

    let app_state = AppState {
        editor_asleep: AtomicBool::new(false),
        preview: Mutex::default(),
        settings: Arc::new(Mutex::new(loaded_settings)),
        profile: Arc::new(Mutex::new(initial_profile)),
        profile_stem: Arc::new(Mutex::new(initial_stem)),
        ctx,
        broadcast: Arc::new(Mutex::new(None)),
        broadcast_status,
        api_server: Arc::new(Mutex::new(None)),
        quit_requested: Arc::new(AtomicBool::new(false)),
    };
    app_state.restart_api();
    if autostart_broadcast {
        app_state.start_broadcast_inner(None);
    }

    let app = tauri::Builder::default()
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            quit_studio,
            get_bootstrap,
            get_preview_frame,
            get_page_thumbnails,
            get_live_status,
            load_profile_cmd,
            save_profile_cmd,
            update_profile_live,
            start_broadcast,
            stop_broadcast,
            set_brightness,
            push_page_once,
            push_poster_once,
            nav_page,
            set_page_lock,
            focus_action,
            send_test_notify,
            list_ports_cmd,
            rescan_plugins,
            save_app_settings_cmd,
            get_autostart_status,
            set_autostart,
            open_plugin_dir,
            open_startup_folder,
            prepare_drag_shortcut,
            pick_file,
            pick_folder
        ])
        .setup(move |app| {
            match wake {
                Ok(event) => listen_for_launch(app.handle().clone(), event),
                Err(e) => log_startup_error(&format!("初始化窗口唤醒事件失败：{e}")),
            }
            // System tray with dynamic actions
            let show_i = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
            let toggle_i = MenuItem::with_id(app, "toggle", "开始 / 停止轮播", true, None::<&str>)?;
            let next_i = MenuItem::with_id(app, "next", "下一页", true, None::<&str>)?;
            let lock_i = MenuItem::with_id(app, "lock", "锁定 / 解锁当前页", true, None::<&str>)?;
            let b100 = MenuItem::with_id(app, "b100", "亮度 100%", true, None::<&str>)?;
            let b60 = MenuItem::with_id(app, "b60", "亮度 60%", true, None::<&str>)?;
            let b25 = MenuItem::with_id(app, "b25", "亮度 25%", true, None::<&str>)?;
            let b0 = MenuItem::with_id(app, "b0", "熄屏 (0%)", true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", "退出 Lumasync Studio", true, None::<&str>)?;
            let sep1 = PredefinedMenuItem::separator(app)?;
            let sep2 = PredefinedMenuItem::separator(app)?;
            let sep3 = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(
                app,
                &[&show_i, &sep1, &toggle_i, &next_i, &lock_i, &sep2, &b100, &b60, &b25, &b0, &sep3, &quit_i],
            )?;

            let tray_res = TrayIconBuilder::with_id("studio")
                .icon(load_tray_icon())
                .tooltip("Lumasync Studio")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let _ = show_or_create_main_window(tray.app_handle());
                    }
                })
                .on_menu_event(|app, event| {
                    let st = app.state::<AppState>();
                    match event.id().as_ref() {
                        "show" => {
                            let _ = show_or_create_main_window(app);
                        }
                        "toggle" => {
                            let is_running = st.broadcast.lock().unwrap().is_some();
                            if is_running {
                                st.stop_broadcast_inner();
                            } else {
                                st.start_broadcast_inner(None);
                            }
                        }
                        "next" => {
                            if let Some(ref h) = *st.broadcast.lock().unwrap() {
                                h.send(BroadcastCmd::NextPage);
                            }
                        }
                        "lock" => {
                            let cur = st.broadcast_status.lock().map(|g| g.locked).unwrap_or(false);
                            if let Some(ref h) = *st.broadcast.lock().unwrap() {
                                h.send(BroadcastCmd::SetLock(!cur));
                            }
                            if let Ok(mut g) = st.broadcast_status.lock() {
                                g.locked = !cur;
                            }
                        }
                        "b100" | "b60" | "b25" | "b0" => {
                            let v: u8 = match event.id().as_ref() {
                                "b100" => 100,
                                "b60" => 60,
                                "b25" => 25,
                                _ => 0,
                            };
                            if let Ok(mut p) = st.profile.lock() {
                                p.brightness = v;
                            }
                            if let Some(ref h) = *st.broadcast.lock().unwrap() {
                                h.send(BroadcastCmd::SetBrightness(v));
                            }
                        }
                        "quit" => quit_studio(app.clone()),
                        _ => {}
                    }
                })
                .build(app);

            if let Err(e) = &tray_res {
                log_startup_error(&format!("系统托盘初始化失败：{e}"));
            }

            let ready = tray_ready(app.handle());
            if !ready { log_startup_error("系统托盘不可用，保留主窗口入口"); }
            if !start_minimized || !ready {
                let _ = show_or_create_main_window(app.handle());
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::Resized(size) = event {
                let asleep = size.width == 0 || size.height == 0 || window.is_minimized().unwrap_or(false);
                let state = window.state::<AppState>();
                if state.editor_asleep.swap(asleep, Ordering::SeqCst) != asleep {
                    if let Some(win) = window.app_handle().get_webview_window("main") {
                        set_editor_sleep(&win, asleep);
                    }
                }
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                let st = window.app_handle().state::<AppState>();
                let min_to_tray = st.current_settings().minimize_to_tray;
                if min_to_tray && !st.quit_requested.load(Ordering::SeqCst) {
                    // Destroy WebView2 completely so background footprint drops to ~10-15 MB pure Rust!
                    api.prevent_close();
                    if tray_ready(window.app_handle()) {
                        st.editor_asleep.store(false, Ordering::SeqCst);
                        let _ = window.destroy();
                        *st.preview.lock().unwrap() = PreviewCache::default();
                    } else {
                        log_startup_error("托盘图标不可用，已改为最小化到任务栏");
                        let _ = window.minimize();
                    }
                } else {
                    st.quit_requested.store(true, Ordering::SeqCst);
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|app_handle, event| {
        if let RunEvent::ExitRequested { api, .. } = event {
            let st = app_handle.state::<AppState>();
            if !st.quit_requested.load(Ordering::SeqCst) && st.current_settings().minimize_to_tray {
                api.prevent_exit();
            }
        }
    });
}
