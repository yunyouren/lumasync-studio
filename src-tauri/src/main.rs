#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod broadcaster;
mod canvas;
mod diagnostics;
mod gallery;
mod instance;
mod local_api;
mod nvml;
mod placement;
mod portable;
mod power_events;
mod power_guard;
mod programs;
mod protocol;
mod settings;
mod system_metrics;
mod telemetry;
mod theme;
mod work;
mod ai_hooks;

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
use tauri::{AppHandle, Emitter, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use theme::{theme_catalog, ScreenTheme, ThemeMeta};

#[derive(Default)]
struct PreviewCache {
    revision: u32,
    key: Option<programs::FrameKey>,
    pixels: Vec<u8>,
}

#[derive(Clone)]
struct PlaybackMenu {
    toggle: MenuItem<tauri::Wry>,
    next: MenuItem<tauri::Wry>,
    lock: MenuItem<tauri::Wry>,
}

impl PlaybackMenu {
    fn refresh(&self, running: bool, locked: bool) {
        let _ = self.toggle.set_text(if running { "停止轮播" } else { "开始轮播" });
        let _ = self.lock.set_text(if locked && running { "解锁当前页" } else { "锁定当前页" });
        let _ = self.lock.set_enabled(running);
        let _ = self.next.set_enabled(running);
    }
}

struct AppState {
    playback_changed: Arc<dyn Fn(bool, bool) + Send + Sync>,
    editor_dirty: AtomicBool,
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

impl AppState {
    fn current_settings(&self) -> AppSettings {
        self.settings.lock().map(|g| g.clone()).unwrap_or_default()
    }

    fn current_profile(&self) -> Profile {
        self.profile.lock().map(|g| g.clone()).unwrap_or_default()
    }

    // Saving after a debounced live edit must not restart the same render twice.
    fn install_profile(&self, mut next: Profile, apply_brightness: bool, stem: &str, switching: bool) {
        let cmd = {
            let mut current = self.profile.lock().unwrap();
            // Tray/API adjustments are transient. An unrelated title edit
            // must neither undo them nor commit them to the profile file.
            if !apply_brightness { next.brightness = current.brightness; }
            if !switching && *current == next { return; }
            current.brightness = next.brightness;
            if !switching && *current == next {
                BroadcastCmd::SetBrightness(next.brightness)
            } else {
                current.clone_from(&next);
                BroadcastCmd::UpdateProfile(next, stem.to_owned())
            }
        };
        if let Some(ref h) = *self.broadcast.lock().unwrap() { h.send(cmd); }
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
            Arc::clone(&self.playback_changed),
        );
        *guard = Some(handle);
    }

    fn stop_broadcast_inner(&self) {
        let mut guard = self.broadcast.lock().unwrap();
        let handle = guard.take();
        if let Some(h) = handle {
            h.stop();
        }
    }

    fn ensure_api(&self) -> Result<(), String> {
        let s = self.current_settings();
        let mut server = self.api_server.lock().unwrap();
        if s.local_api_enabled && server.as_ref().is_some_and(|api| api.listening_on(s.local_api_port)) {
            return Ok(());
        }
        if let Some(srv) = server.take() { srv.stop(); }
        if !s.local_api_enabled { return Ok(()); }
        let bcast = Arc::clone(&self.broadcast);
        let bstatus = Arc::clone(&self.broadcast_status);
        let settings_ref = Arc::clone(&self.settings);
        let profile_ref = Arc::clone(&self.profile);
        let ctx_ref = Arc::clone(&self.ctx);
        let changed = self.playback_changed.clone();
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
            ApiCommand::Broadcast(action) => {
                let mut g = bcast.lock().unwrap();
                match (action.as_str(), g.is_some()) {
                    ("start" | "toggle", false) => {
                        let p = profile_ref.lock().unwrap().clone();
                        let st = settings_ref.lock().unwrap().clone();
                        *g = Some(spawn_broadcaster(
                            p, st, ctx_ref.clone(), None, bstatus.clone(), changed.clone(),
                        ));
                    }
                    ("stop" | "toggle", true) => {
                        if let Some(h) = g.take() { h.stop(); }
                    }
                    _ => {}
                }
            }
        };
        *server = Some(start_api_server(s.local_api_port, Arc::clone(&self.broadcast_status), on_cmd)
            .inspect_err(|e| log_startup_error(&format!("本地 API 启动失败：{e}")))?);
        Ok(())
    }
}

#[derive(Serialize)]
struct BootstrapPayload {
    schemas: Vec<ProgramSchema>,
    themes: Vec<ThemeMeta>,
    profiles: Vec<String>,
    profile_stem: String,
    editor_dirty: bool,
    live_draft: Option<Profile>,
    profile: Profile,
    settings: AppSettings,
    ports: Vec<PortInfo>,
    autostart: autostart::AutostartStatus,
    status: BroadcastStatus,
    api_port: Option<u16>,
    app_root: String,
    portable: bool,
    version: &'static str,
    build: &'static str,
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

fn webview_data_dir() -> Result<std::path::PathBuf, String> {
    let dir = settings::cache_dir().join("webview");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("无法创建本地缓存，请把程序完整解压到可写目录。{} · {e}", dir.display()))?;
    Ok(dir)
}

fn log_startup_error(msg: &str) {
    diagnostics::log(msg, true);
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
fn set_editor_dirty(state: tauri::State<'_, AppState>, dirty: bool) {
    state.editor_dirty.store(dirty, Ordering::SeqCst);
}

#[tauri::command]
fn close_saved_editor(app: AppHandle) -> Result<(), String> {
    if app.state::<AppState>().editor_dirty.load(Ordering::SeqCst) {
        return Err("仍有未保存的编辑".into());
    }
    if let Some(win) = app.get_webview_window("main") {
        win.close().map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn request_user_quit(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.editor_dirty.load(Ordering::SeqCst) {
        if show_or_create_main_window(app).is_ok() {
            if let Err(e) = app.emit("editor-quit-request", ()) {
                log_startup_error(&format!("未能显示草稿保存提示：{e}"));
            }
        }
        return;
    }
    quit_studio(app.clone());
}

#[tauri::command]
fn quit_studio(app: AppHandle) {
    let st = app.state::<AppState>();
    if st.quit_requested.swap(true, Ordering::SeqCst) { return; }
    placement::save(&app);
    let api = st.api_server.lock().unwrap().take();
    if let Some(srv) = api { srv.stop(); }
    st.stop_broadcast_inner();
    app.exit(0);
}

fn show_or_create_main_window(app: &AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        if app.state::<AppState>().editor_asleep.swap(false, Ordering::SeqCst) {
            set_editor_sleep(&win, false);
        }
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        #[cfg(windows)]
        apply_dark_titlebar(&win);
        return Ok(());
    }
    let data_dir = webview_data_dir()?;
    let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("Lumasync Studio — 小屏内容工坊")
        .disable_drag_drop_handler()
        .data_directory(data_dir)
        .background_color(tauri::window::Color(11, 13, 18, 255))
        .inner_size(1380.0, 840.0)
        .min_inner_size(1120.0, 700.0)
        .center()
        .visible(false);
    match builder.build() {
        Ok(win) => {
            #[cfg(windows)]
            apply_dark_titlebar(&win);
            placement::restore(&win);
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
fn get_diagnostics(app: AppHandle) -> Value {
    diagnostics::report(Some(&app), true)
}

#[tauri::command]
fn get_bootstrap(state: tauri::State<'_, AppState>) -> BootstrapPayload {
    let s = state.current_settings();
    let stem = state.profile_stem.lock().unwrap().clone();
    // A reloaded WebView can have an unsaved live profile in memory. Recovery
    // must compare the draft with the file, not with its own live copy.
    let dirty = state.editor_dirty.load(Ordering::SeqCst);
    let runtime = state.current_profile();
    let p = Profile::load(&stem).unwrap_or_else(|_| runtime.clone());
    let api_port = state.api_server.lock().unwrap().as_ref().map(|a| a.bound_port);
    let bstatus = state.broadcast_status.lock().unwrap().clone();
    BootstrapPayload {
        schemas: state.ctx.all_schemas(),
        themes: theme_catalog(),
        profiles: list_profile_stems(),
        profile_stem: stem,
        editor_dirty: dirty,
        live_draft: dirty.then_some(runtime),
        profile: p,
        autostart: autostart::status(s.start_minimized, s.autostart_broadcast, None),
        settings: s,
        ports: list_ports(),
        status: bstatus,
        api_port,
        app_root: app_root().to_string_lossy().to_string(),
        portable: portable::is_portable(),
        version: diagnostics::VERSION,
        build: diagnostics::BUILD,
    }
}

#[tauri::command]
fn get_preview_frame(state: tauri::State<'_, AppState>, page: ProfilePage, revision: Option<u32>) -> PreviewPayload {
    let theme = state.current_theme();
    let mut cache = state.preview.lock().unwrap();
    let stem = state.profile_stem.lock().unwrap().clone();
    let plan = state.ctx.prepare(&page, &theme, &stem, false);
    let synced = revision == Some(cache.revision) && !cache.pixels.is_empty();
    let mut data_url = None;
    if !synced || plan.key.is_none() || cache.key != plan.key {
        let canvas = state.ctx.render_prepared(&page, &theme, &plan);
        if !synced || cache.pixels != canvas.pixmap.data() {
            data_url = Some(format!("data:image/png;base64,{}", B64.encode(canvas.to_png_bytes())));
            cache.revision = cache.revision.wrapping_add(1);
            cache.pixels = canvas.pixmap.take();
        }
        cache.key = plan.key;
    }
    let accent = theme::hex_of(theme.accent_primary);
    let refresh_ms = plan.due.saturating_duration_since(std::time::Instant::now())
        .as_millis().clamp(1, 60_000) as u64;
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
    let stem = state.profile_stem.lock().unwrap().clone();
    pages
        .iter()
        .map(|pg| {
            let png = state.ctx.render_page(pg, &theme, &stem).to_png_1x();
            format!("data:image/png;base64,{}", B64.encode(png))
        })
        .collect()
}

#[derive(Serialize)]
struct EditorStatus {
    #[serde(flatten)]
    status: BroadcastStatus,
    runtime_brightness: u8,
    data_url: Option<String>,
}

#[tauri::command]
fn get_live_status(state: tauri::State<'_, AppState>, revision: Option<u32>) -> EditorStatus {
    let status = state.broadcast_status.lock().unwrap().clone();
    // No PNG work for hidden windows, editing, or an unchanged frame. Release
    // the broadcaster's lock before encoding; never render a second timeline.
    let data_url = revision.filter(|&r| r != status.frame_revision)
        .and(status.frame.as_ref())
        .map(|frame| format!("data:image/png;base64,{}", B64.encode(frame.to_png_bytes())));
    let runtime_brightness = state.profile.lock().unwrap().brightness;
    EditorStatus { status, runtime_brightness, data_url }
}

#[tauri::command]
fn profile_command(
    state: tauri::State<'_, AppState>,
    current: String,
    action: settings::ProfileAction,
    target: String,
    profile: Option<Profile>,
    update_brightness: Option<bool>,
) -> Result<settings::Selection, String> {
    let mut stem = state.profile_stem.lock().unwrap();
    if *stem != current { return Err("当前方案已变化，请重新打开编辑器".into()); }
    let apply_brightness = match action {
        settings::ProfileAction::Save => update_brightness.unwrap_or(true),
        settings::ProfileAction::Rename => false,
        _ => true,
    };
    let rename = matches!(action, settings::ProfileAction::Rename);
    let delete = matches!(action, settings::ProfileAction::Delete);
    let copy = matches!(action, settings::ProfileAction::Copy);
    let selected = settings::change_profile(
        &app_root(), &mut state.settings.lock().unwrap(), &current, action, &target, profile,
    )?;
    *stem = selected.profile_stem.clone();
    if rename || delete { state.ctx.move_timers(&current, rename.then_some(stem.as_str())); }
    if copy { state.ctx.move_timers(&stem, None); }
    state.install_profile(selected.profile.clone(), apply_brightness, &stem, current != *stem);
    Ok(selected)
}

#[tauri::command]
fn update_profile_live(
    state: tauri::State<'_, AppState>, current: String, profile: Profile,
    update_brightness: Option<bool>,
) -> Result<(), String> {
    let stem = state.profile_stem.lock().unwrap();
    if *stem != current { return Err("当前方案已变化，请重新打开编辑器".into()); }
    state.install_profile(profile.normalize(), update_brightness.unwrap_or(true), &stem, false);
    Ok(())
}

#[tauri::command]
fn start_broadcast(state: tauri::State<'_, AppState>, port: Option<String>) -> Result<(), String> {
    if !state.current_profile().pages.iter().any(|p| p.enabled) {
        return Err("请先启用至少一个轮播页面".into());
    }
    state.start_broadcast_inner(port);
    Ok(())
}

#[tauri::command]
fn stop_broadcast(state: tauri::State<'_, AppState>) {
    state.stop_broadcast_inner();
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
    let rgb = state.ctx.render_page(&page, &theme, &state.current_settings().last_profile).to_rgb888();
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
        return Err("轮播中请先停止轮播，再显示演示海报。".into());
    }
    let poster_path = settings::program_dir().join("demo_poster.png");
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
    Ok(format!("已发送演示海报 ({} · {fw})", screen.port_name))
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
}

#[tauri::command]
fn ai_sources(state: tauri::State<'_, AppState>) -> Vec<work::SourceActivity> {
    state.ctx.work.ai.lock().unwrap().activity()
}

#[tauri::command]
fn get_todos(state: tauri::State<'_, AppState>) -> Result<Vec<work::Todo>, String> {
    state.ctx.work.todos.lock().unwrap().clone()
}

#[tauri::command]
fn save_todos(state: tauri::State<'_, AppState>, items: Vec<work::Todo>) -> Result<(), String> {
    state.ctx.work.save(items)?;
    if let Some(h) = state.broadcast.lock().unwrap().as_ref() {
        h.send(BroadcastCmd::Refresh);
    }
    Ok(())
}

fn receive_ai(app: &AppHandle, msg: work::Message) {
    let state = app.state::<AppState>();
    let provider = msg.provider;
    let change = state.ctx.work.ai.lock().unwrap().receive(msg, std::time::Instant::now());
    if let Some(kind) = change {
        if let Some(h) = state.broadcast.lock().unwrap().as_ref() {
            h.send(BroadcastCmd::Ai(provider, kind));
        }
    }
    // Receipt time also changes for an event that leaves the card unchanged.
    if app.get_webview_window("main").is_some() {
        let _ = app.emit("ai-update", json!({"provider": provider, "changed": change.is_some()}));
    }
}

#[tauri::command]
fn focus_action(state: tauri::State<'_, AppState>, page: ProfilePage, action: String) {
    state.ctx.focus_action(&state.current_settings().last_profile, &page, &action);
    if let Some(ref h) = *state.broadcast.lock().unwrap() {
        // The editor and broadcaster share the same focus state.
        h.send(BroadcastCmd::Refresh);
    }
}

#[tauri::command]
fn send_test_notify(state: tauri::State<'_, AppState>) -> Result<(), String> {
    {
        let s = state.broadcast_status.lock().unwrap();
        if !s.connected || s.blanked || s.no_pages { return Err("请在小屏已连接并亮屏时测试插播".into()); }
    }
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
        Err("请先点击「开始轮播」后再测试通知插播。".into())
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
    let mut settings = settings;
    settings.last_profile = state.profile_stem.lock().unwrap().clone();
    let saved = settings.save_to(&settings_path())?;
    let autostart_update_error = if old.start_minimized != saved.start_minimized
        || old.autostart_broadcast != saved.autostart_broadcast
    {
        let before = autostart::status(old.start_minimized, old.autostart_broadcast, None);
        if before.enabled && !before.other_install && !before.can_rebind {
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
    // A previous bind may have failed even if the saved port has not changed.
    let api_update_error = state.ensure_api().err();
    if let Some(ref h) = *state.broadcast.lock().unwrap() {
        h.send(BroadcastCmd::UpdateSettings(saved.clone()));
    }
    let api_port = state.api_server.lock().unwrap().as_ref().map(|a| a.bound_port);
    Ok(json!({
        "settings": saved,
        "api_port": api_port,
        "api_update_error": api_update_error,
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
    let before = autostart::status(s.start_minimized, s.autostart_broadcast, None);
    let rebind = method.as_deref() == Some("rebind");
    if before.other_install || before.can_rebind != rebind || (rebind && !enabled) {
        return Err(autostart::AutostartError { permission_denied: false,
            message: "启动项已变化或属于另一份程序，请重新检查。未修改启动项。".into() });
    }
    if rebind {
        autostart::refresh_existing(s.start_minimized, s.autostart_broadcast)?;
    } else if enabled {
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
    dlg.pick_file().map(|p| settings::relative_path(&app_root(), &p))
}

#[tauri::command]
fn pick_folder(title: Option<String>) -> Option<String> {
    let mut dlg = rfd::FileDialog::new();
    if let Some(t) = title {
        dlg = dlg.set_title(&t);
    }
    dlg.pick_folder().map(|p| settings::relative_path(&app_root(), &p))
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
        let rgb = ctx.render_page(&page, &theme, "").to_rgb888();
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
        "version": diagnostics::VERSION,
        "build": diagnostics::BUILD,
        "root": app_root().to_string_lossy(),
        "portable": portable::is_portable(),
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
    if std::fs::write(out_path, serde_json::to_string_pretty(&report).unwrap()).is_err() { return 2; }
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
    if args.get(1).is_some_and(|arg| arg == "--export-portable") {
        let result = match &args[2..] {
            [path] => std::path::absolute(path).map_err(|e| e.to_string()).and_then(|path| {
                portable::prepare()?;
                portable::export(&path)
            }),
            _ => Err("请指定一个新的 ZIP 文件路径".into()),
        };
        match result {
            Ok(output) => { let _ = instance::print_report(&json!({"export": output})); }
            Err(error) => {
                let _ = instance::print_report(&json!({"error": error}));
                std::process::exit(1);
            }
        }
        return;
    }
    if args.get(1).map(String::as_str) == Some("--ai-hooks") {
        let result = match args.get(2).and_then(|arg| serde_json::from_value::<work::Provider>(json!(arg)).ok()) {
            Some(provider) if args.len() == 4 => match args[3].as_str() {
                "enable" => ai_hooks::ai_hooks(provider, Some(true), None),
                "remove" => ai_hooks::ai_hooks(provider, Some(false), None),
                "status" => ai_hooks::ai_hooks(provider, None, None),
                _ => Err("无效操作".into()),
            },
            _ => Err("无效来源".into()),
        };
        match result {
            Ok(status) => { let _ = instance::print_report(&json!({"status":status})); }
            Err(error) => {
                let _ = instance::print_report(&json!({"error":error}));
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(provider) = work::Provider::ALL.into_iter().find(|p| args.get(1).map(String::as_str) == Some(p.flag())) {
        use std::io::Read;
        let mut buf = Vec::new();
        if std::io::stdin().take(8 * 1024 * 1024).read_to_end(&mut buf).is_ok() {
            if let Some(msg) = work::parse(provider, &buf) { let _ = instance::send_ai(msg); }
        }
        return;
    }
    match instance::parse(&args[1..]) {
        Err(message) => {
            log_startup_error(&message);
            std::process::exit(2);
        }
        Ok(Some(control)) => {
            if let Err(message) = instance::run(control) {
                let _ = instance::print_report(&json!({"error": message}));
                log_startup_error(&message);
                std::process::exit(1);
            }
            return;
        }
        Ok(None) => {}
    }
    if args.iter().any(|a| a == "--selftest") {
        if let Err(e) = portable::prepare() {
            let _ = instance::print_report(&json!({"error":e}));
            std::process::exit(1);
        }
        std::process::exit(run_selftest());
    }
    let start_minimized = args.iter().any(|a| a == "--minimized");
    let _single_instance = match instance::acquire() {
        Ok(Some(handle)) => handle,
        Ok(None) => {
            if start_minimized || args.iter().any(|a| a == "--autostart-broadcast") { return; }
            if let Some(exe) = instance::other_running_copy() {
                show_error_dialog("另一份 Lumasync Studio 正在运行",
                    &format!("请先从托盘退出下方程序，再打开此副本，以免使用错误的方案。\n{exe}"));
                return;
            }
            if instance::show().is_ok() { return; }
            show_error_dialog("Lumasync Studio 已运行", "正在运行的版本未响应。请退出旧版，再打开新版。");
            return;
        }
        Err(e) => {
            let msg = format!("无法检查已运行的程序 · {e}\n{}", portable::LOCATION_HINT);
            log_startup_error(&msg);
            if !start_minimized { show_error_dialog("Lumasync Studio 启动受限", &msg); }
            std::process::exit(1);
        }
    };
    if let Err(e) = portable::prepare() {
        show_error_dialog("便携版目录不可写", &e);
        return;
    }
    let autostart_broadcast = args.iter().any(|a| a == "--autostart-broadcast");
    diagnostics::trim_weather(&settings::cache_dir());
    diagnostics::log(&format!("启动 v{} #{}，托盘={start_minimized} 自动轮播={autostart_broadcast}",
        diagnostics::VERSION, diagnostics::BUILD), false);
    let profile_arg = args
        .windows(2)
        .find(|w| w[0] == "--profile")
        .map(|w| w[1].clone());

    let mut loaded_settings = AppSettings::load_from(&settings_path());
    let requested = profile_arg.unwrap_or_else(|| loaded_settings.last_profile.clone());
    let (initial_stem, mut initial_profile) = match Profile::load(&requested) {
        Ok(p) => (requested, p),
        Err(e) => {
            log_startup_error(&format!("读取上次方案失败，已尝试使用其他可用方案：{e}"));
            list_profile_stems().into_iter()
                .find_map(|stem| Profile::load(&stem).ok().map(|p| (stem, p)))
                .unwrap_or_else(|| ("default".into(), Profile::default()))
        }
    };
    loaded_settings.last_profile = initial_stem.clone();
    // A local upgrade may restore transient controls without saving them to the profile.
    let resume_page = args.iter().find_map(|a| a.strip_prefix("--resume-page=")?.parse::<usize>().ok());
    let resume_lock = args.iter().any(|a| a == "--resume-locked");
    if let Some(level) = args.iter().find_map(|a| a.strip_prefix("--resume-brightness=")?.parse::<u8>().ok()) {
        initial_profile.brightness = level.min(100);
    }

    let ctx = RenderContext::new(loaded_settings.clock_font.clone());
    let broadcast_status = Arc::new(Mutex::new(BroadcastStatus {
        brightness: initial_profile.brightness,
        message: "待机 · 串口未占用".into(),
        ..Default::default()
    }));

    let menu_items = Arc::new(std::sync::OnceLock::<PlaybackMenu>::new());
    let observer = Arc::clone(&menu_items);
    let app_state = AppState {
        playback_changed: Arc::new(move |running, locked| {
            if let Some(menu) = observer.get() {
                // Never wait on a menu operation from a worker the UI may be joining.
                let items = menu.clone();
                let _ = menu.toggle.app_handle().run_on_main_thread(move || items.refresh(running, locked));
            }
        }),
        editor_dirty: AtomicBool::new(false),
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

    let app = tauri::Builder::default()
        .manage(app_state)
        .invoke_handler(tauri::generate_handler![
            quit_studio,
            set_editor_dirty,
            close_saved_editor,
            get_bootstrap,
            portable::read_drafts,
            portable::store_drafts,
            portable::collect_media,
            portable::export_portable,
            get_diagnostics,
            get_preview_frame,
            get_page_thumbnails,
            get_live_status,
            profile_command,
            update_profile_live,
            start_broadcast,
            stop_broadcast,
            push_page_once,
            push_poster_once,
            nav_page,
            set_page_lock,
            get_todos,
            save_todos,
            ai_hooks::ai_hooks,
            ai_sources,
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
            if let Err(e) = instance::listen(app.handle().clone()) {
                log_startup_error(&format!("初始化窗口控制事件失败：{e}"));
            }
            // System tray with dynamic actions
            let show_i = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
            let toggle_i = MenuItem::with_id(app, "toggle", "开始轮播", true, None::<&str>)?;
            let next_i = MenuItem::with_id(app, "next", "下一页", false, None::<&str>)?;
            let lock_i = MenuItem::with_id(app, "lock", "锁定当前页", false, None::<&str>)?;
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

            let items = PlaybackMenu { toggle: toggle_i, next: next_i, lock: lock_i };
            let _ = menu_items.set(items.clone());
            app.manage(items);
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
                        "quit" => request_user_quit(app),
                        _ => {}
                    }
                })
                .build(app);

            if let Err(e) = &tray_res {
                log_startup_error(&format!("系统托盘初始化失败：{e}"));
            }

            let state = app.state::<AppState>();
            app.manage(power_events::Notifications::register(&state.broadcast));
            let _ = state.ensure_api();
            if autostart_broadcast {
                state.start_broadcast_inner(None);
                if let Some(ref handle) = *state.broadcast.lock().unwrap() {
                    if let Some(i) = resume_page { handle.send(BroadcastCmd::ResumePage(i)); }
                    if resume_lock { handle.send(BroadcastCmd::SetLock(true)); }
                }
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
                // Leave the event loop alive until the pending disk write completes.
                let asleep = asleep && !state.editor_dirty.load(Ordering::SeqCst);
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
                    placement::save(window.app_handle());
                    // Closing during debounce must flush first. A failed write
                    // leaves the window open with its draft and retry controls.
                    api.prevent_close();
                    if tray_ready(window.app_handle()) {
                        if st.editor_dirty.load(Ordering::SeqCst) {
                            let _ = window.emit("editor-close-request", ());
                        } else {
                            st.editor_asleep.store(false, Ordering::SeqCst);
                            let _ = window.destroy();
                            *st.preview.lock().unwrap() = PreviewCache::default();
                        }
                    } else {
                        log_startup_error("托盘图标不可用，已改为最小化到任务栏");
                        let _ = window.minimize();
                    }
                } else if !st.quit_requested.load(Ordering::SeqCst) {
                    api.prevent_close();
                    request_user_quit(window.app_handle());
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
