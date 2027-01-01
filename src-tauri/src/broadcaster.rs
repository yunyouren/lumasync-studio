//! Headless broadcast thread: auto-reconnect, hot updates, power guard, notifications.

use crate::canvas::{render_notification_card, Canvas2x};
use crate::power_guard::compute_screen_policy;
use crate::programs::RenderContext;
use crate::protocol::LumasyncScreen;
use crate::settings::{AppSettings, Profile};
use crate::theme::ScreenTheme;
use chrono::Local;
use image::RgbaImage;
use serde::Serialize;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub enum BroadcastCmd {
    SetBrightness(u8),
    UpdateProfile(Profile, String),
    UpdateSettings(AppSettings),
    NextPage,
    PrevPage,
    SelectPage(usize),
    ResumePage(usize),
    SetLock(bool),
    Refresh,
    Ai(crate::work::Provider, crate::work::Kind),
    BeforeSleep(Sender<()>),
    Resume,
    Notify {
        title: String,
        body: String,
        badge: String,
        accent: String,
        duration_sec: f64,
    },
    PushImage {
        image: RgbaImage,
        duration_sec: f64,
    },
    Stop,
}

#[derive(Clone, Serialize, Default)]
pub struct BroadcastStatus {
    pub running: bool,
    pub connected: bool,
    pub reconnecting: bool,
    pub blanked: bool,
    pub no_pages: bool,
    pub waiting_content: bool,
    pub locked: bool,
    pub port: String,
    pub firmware: String,
    pub active_index: usize,
    pub active_page_id: String,
    pub active_page_name: String,
    pub brightness: u8,
    pub effective_brightness: u8,
    pub message: String,
    pub error: Option<String>,
    pub renders: u64,
    pub updates: u64,
    pub chunks: u64,
    // The editor follows the last successful write, not the next scheduled page.
    pub displayed_page_id: String,
    pub displayed_page_name: String,
    pub overlay: bool,
    pub frame_revision: u32,
    #[serde(skip)]
    pub frame: Option<Arc<Canvas2x>>,
}

impl BroadcastStatus {
    fn blank_message(&self) -> &'static str {
        if self.no_pages { "无启用页 · 已熄屏" }
        else if self.waiting_content { "等待可用内容 · 已熄屏" }
        else { "小屏已调至零亮度并清屏" }
    }

    fn clear_frame(&mut self) {
        self.displayed_page_id.clear();
        self.displayed_page_name.clear();
        self.overlay = false;
        self.frame = None;
        self.frame_revision = 0;
    }

    fn record_frame(&mut self, canvas: &Arc<Canvas2x>, overlay: bool, chunks: usize) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT_FRAME: AtomicU32 = AtomicU32::new(1);
        self.renders += 1;
        self.updates += u64::from(chunks > 0);
        self.chunks += chunks as u64;
        if chunks > 0 || self.frame.is_none() {
            self.frame = Some(Arc::clone(canvas));
            self.frame_revision = NEXT_FRAME.fetch_add(1, Ordering::Relaxed);
        }
        self.overlay = overlay;
        if overlay {
            self.displayed_page_id.clear();
            self.displayed_page_name.clear();
        } else {
            self.displayed_page_id.clone_from(&self.active_page_id);
            self.displayed_page_name.clone_from(&self.active_page_name);
        }
    }
}

#[allow(dead_code)]
pub struct BroadcastHandle {
    pub tx: Sender<BroadcastCmd>,
    status: Arc<Mutex<BroadcastStatus>>,
    join: Option<std::thread::JoinHandle<()>>,
}

#[allow(dead_code)]
impl BroadcastHandle {
    pub fn snapshot(&self) -> BroadcastStatus {
        self.status.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn send(&self, cmd: BroadcastCmd) {
        let _ = self.tx.send(cmd);
    }

    pub fn stop(mut self) {
        let _ = self.tx.send(BroadcastCmd::Stop);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

type StateChanged = Arc<dyn Fn(bool, bool) + Send + Sync>;

struct Toast {
    until: Instant,
    content: ToastContent,
    rendered: bool,
    ai: bool,
}

enum ToastContent {
    Image(RgbaImage),
    Text(String, String, String, String),
}

impl Toast {
    fn new(content: ToastContent, duration: f64) -> Self {
        let seconds = if duration.is_finite() { duration.clamp(1., 120.) } else { 1. };
        Self {
            until: Instant::now() + Duration::from_secs_f64(seconds),
            content,
            rendered: false,
            ai: false,
        }
    }

    fn render(&self, ctx: &RenderContext, theme: &ScreenTheme) -> Canvas2x {
        match &self.content {
            ToastContent::Image(img) => {
                let mut c = Canvas2x::new(Arc::clone(&ctx.fonts));
                c.fill_theme_bg(theme);
                c.blit_rgba_cover(img, 0., 0., 428., 140., 0.);
                c
            }
            ToastContent::Text(t, b, bd, ac) => {
                render_notification_card(Arc::clone(&ctx.fonts), theme, t, b, bd, ac)
            }
        }
    }
}

// Desired state survives a failed handshake, a failed write and the entire retry delay.
// A disconnected screen has no queue of old frames to replay on reconnect.
struct Playback {
    settings: AppSettings,
    profile: Profile,
    idx: usize,
    locked: bool,
    manual: bool,
    waiting_content: bool,
    started: Instant,
    toast: Option<Toast>,
}

impl Playback {
    fn new(mut profile: Profile, settings: AppSettings) -> Self {
        profile.brightness = profile.brightness.min(100);
        Self {
            profile,
            settings,
            idx: 0,
            locked: false,
            manual: false,
            waiting_content: false,
            started: Instant::now(),
            toast: None,
        }
    }

    fn pages(&self) -> impl Iterator<Item = &crate::settings::ProfilePage> + Clone {
        self.profile.pages.iter().filter(|p| p.enabled)
    }

    fn select(&mut self, index: usize) {
        self.idx = index.min(self.pages().count().saturating_sub(1));
        self.started = Instant::now();
        self.manual = false;
        self.waiting_content = false;
        self.toast = None;
    }

    fn next_available(&self, ctx: &RenderContext, start: usize) -> Option<usize> {
        let count = self.pages().count();
        self.pages().cycle().skip(start).take(count).enumerate().find_map(|(offset, pg)| {
            let skip = pg.settings.get("skip_idle").and_then(|v| v.as_bool()) == Some(true);
            let idle = skip && match pg.program.as_str() {
                "todos" => ctx.work.card(false, 1, false).rows.is_empty(),
                "ai_status" => !ctx.work.ai.lock().unwrap().has_active(Instant::now()),
                "now_playing" => ctx.media.is_empty(),
                _ => false,
            };
            (!idle).then_some((start + offset) % count)
        })
    }

    // Recheck conditional content on events and on the power-policy tick. A
    // manual selection is shown for one normal dwell, a lock until unlocked.
    fn display_level(&mut self, ctx: &RenderContext, protected: bool, level: u8) -> u8 {
        let Some(duration) = self.pages().nth(self.idx).map(|p| p.duration) else {
            self.toast = None;
            self.waiting_content = false;
            return 0;
        };
        if protected || level == 0 {
            self.waiting_content = false;
            return 0;
        }
        self.manual &= self.started.elapsed().as_secs_f64() < duration;
        self.waiting_content = false;
        if !self.locked && !self.manual && self.toast.is_none() {
            match self.next_available(ctx, self.idx) {
                Some(next) if next != self.idx => self.select(next),
                None => {
                    self.waiting_content = true;
                    return 0;
                }
                _ => {}
            }
        }
        level
    }

    fn apply(&mut self, cmd: BroadcastCmd, ctx: &RenderContext) -> bool {
        match cmd {
            BroadcastCmd::Stop => return false,
            BroadcastCmd::SetBrightness(v) => self.profile.brightness = v.min(100),
            BroadcastCmd::UpdateProfile(mut p, stem) => {
                let switching = stem != self.settings.last_profile;
                self.settings.last_profile = stem;
                let old = self.pages().nth(self.idx).map(|pg| pg.id.clone());
                p.brightness = p.brightness.min(100);
                self.profile = p;
                let new_index = self.pages().position(|pg| Some(&pg.id) == old.as_ref());
                if self.pages().next().is_none() { self.locked = false; }
                match new_index {
                    Some(i) => self.idx = i,
                    None => self.select(if switching { 0 } else { self.idx }),
                }
            }
            BroadcastCmd::UpdateSettings(s) => {
                ctx.set_clock_font(&s.clock_font);
                self.settings = s;
            }
            BroadcastCmd::NextPage | BroadcastCmd::PrevPage => {
                let count = self.pages().count();
                if count > 0 {
                    let step = if matches!(cmd, BroadcastCmd::NextPage) {
                        1
                    } else {
                        count - 1
                    };
                    self.select((self.idx + step) % count);
                    self.manual = true;
                }
            }
            BroadcastCmd::ResumePage(i) => self.select(i),
            BroadcastCmd::SelectPage(i) => {
                self.select(i);
                self.manual = true;
            }
            BroadcastCmd::SetLock(value) => {
                self.locked = value && self.pages().next().is_some();
                self.manual = false;
                self.started = Instant::now();
            }
            BroadcastCmd::Ai(provider, kind) => {
                use crate::work::Kind;
                let alerts = self.pages().any(|pg| pg.program == "ai_status"
                    && pg.settings.get(if kind == Kind::Ended { "end_alerts" } else { "alerts" })
                        .or_else(|| pg.settings.get("alerts")).and_then(|v| v.as_bool()) != Some(false));
                if alerts && !self.locked && self.toast.is_none() && matches!(kind, Kind::Priority | Kind::Ended) {
                    let (title, body, color, duration) = if kind == Kind::Priority {
                        ("请求授权", "请返回应用查看", "#ec852b", 8.)
                    } else {
                        ("本轮结束", "请返回应用查看结果", "#28b881", 5.)
                    };
                    let mut toast = Toast::new(ToastContent::Text(title.into(), body.into(), provider.label().into(), color.into()), duration);
                    toast.ai = true;
                    self.toast = Some(toast);
                }
            }
            BroadcastCmd::Refresh | BroadcastCmd::BeforeSleep(_) | BroadcastCmd::Resume => {}
            BroadcastCmd::Notify {
                title,
                body,
                badge,
                accent,
                duration_sec,
            } => {
                self.toast = Some(Toast::new(
                    ToastContent::Text(title, body, badge, accent),
                    duration_sec,
                ));
            }
            BroadcastCmd::PushImage {
                image,
                duration_sec,
            } => {
                self.toast = Some(Toast::new(ToastContent::Image(image), duration_sec));
            }
        }
        true
    }

    fn publish(&self, s: &mut BroadcastStatus) {
        s.brightness = self.profile.brightness;
        s.locked = self.locked;
        s.active_index = self.idx;
        let pg = self.pages().nth(self.idx);
        s.no_pages = pg.is_none();
        s.waiting_content = self.waiting_content;
        if s.connected && s.blanked { s.message = s.blank_message().into(); }
        s.active_page_id = pg.map(|p| p.id.clone()).unwrap_or_default();
        s.active_page_name = pg.map(|p| p.name.clone()).unwrap_or_default();
    }
}

pub fn spawn_broadcaster(
    initial_profile: Profile,
    mut initial_settings: AppSettings,
    ctx: Arc<RenderContext>,
    explicit_port: Option<String>,
    shared_status: Arc<Mutex<BroadcastStatus>>,
    changed: StateChanged,
) -> BroadcastHandle {
    if let Some(p) = explicit_port {
        initial_settings.port = p;
    }
    let (tx, rx) = mpsc::channel();
    let status = Arc::clone(&shared_status);
    let join = std::thread::Builder::new()
        .name("lumasync-broadcast".into())
        .spawn(move || {
            let mut playback = Playback::new(initial_profile, initial_settings);
            run(&mut playback, &ctx, &rx, &status, &changed, |port| {
                let mut screen = LumasyncScreen::open(port)?;
                let firmware = screen.handshake()?;
                Ok((screen, firmware))
            });
        })
        .expect("spawn broadcast thread");
    BroadcastHandle {
        tx,
        status: shared_status,
        join: Some(join),
    }
}

fn run(
    player: &mut Playback,
    ctx: &RenderContext,
    rx: &Receiver<BroadcastCmd>,
    status: &Mutex<BroadcastStatus>,
    changed: &StateChanged,
    mut open: impl FnMut(Option<&str>) -> Result<(LumasyncScreen, String), String>,
) {
    let update = |f: &dyn Fn(&mut BroadcastStatus)| {
        if let Ok(mut s) = status.lock() {
            f(&mut s);
        }
    };
    update(&|s| {
        *s = BroadcastStatus {
            running: true,
            message: "正在连接小屏…".into(),
            ..Default::default()
        };
        player.publish(s);
    });
    changed(true, player.locked);
    let mut retry = Duration::from_secs(1);
    let mut retry_at = Instant::now();
    let mut screen: Option<LumasyncScreen> = None;
    let mut brightness = None;
    let mut blanked = false;
    let mut policy_due = Instant::now();
    let mut frame_due = Instant::now();
    let mut last_frame = None;
    let mut wire = vec![0; crate::protocol::RGB565_BYTES];
    let mut theme = ScreenTheme::from_id(&player.settings.theme, &player.settings.wallpaper_path);
    let mut wake = Instant::now();

    'running: loop {
        let pending = match rx.recv_timeout(wake.saturating_duration_since(Instant::now())) {
            Ok(cmd) => Some(cmd),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let mut sleep_ack = None;
        if let Some(first) = pending {
            let old_port = player.settings.port.clone();
            let old_lock = player.locked;
            let mut settings_changed = false;
            let mut redraw = false;
            for cmd in std::iter::once(first).chain(rx.try_iter()) {
                if let BroadcastCmd::BeforeSleep(done) = cmd {
                    sleep_ack = Some(done);
                    continue;
                }
                if matches!(cmd, BroadcastCmd::Resume) {
                    // A USB reset during sleep can invalidate both the serial handle
                    // and the device's brightness, even if the desktop is still dark.
                    screen = None;
                    retry_at = Instant::now();
                    retry = Duration::from_secs(1);
                }
                if matches!(cmd, BroadcastCmd::Ai(..)) && (screen.is_none() || blanked) {
                    continue;
                }
                redraw |= !matches!(
                    cmd,
                    BroadcastCmd::SetBrightness(_) | BroadcastCmd::SetLock(_)
                );
                settings_changed |= matches!(cmd, BroadcastCmd::UpdateSettings(_));
                if !player.apply(cmd, ctx) {
                    break 'running;
                }
            }
            if settings_changed {
                theme =
                    ScreenTheme::from_id(&player.settings.theme, &player.settings.wallpaper_path);
                if old_port != player.settings.port {
                    screen = None;
                    retry_at = Instant::now();
                    retry = Duration::from_secs(1);
                }
            }
            update(&|s| player.publish(s));
            if player.locked != old_lock {
                changed(true, player.locked);
            }
            policy_due = Instant::now();
            if redraw {
                frame_due = Instant::now();
                last_frame = None;
            }
        }
        if screen.is_none() && Instant::now() < retry_at {
            wake = retry_at;
            continue;
        }

        let result = (|| -> Result<(), String> {
            if screen.is_none() {
                let port = player.settings.port.trim();
                let (device, firmware) =
                    open((!port.is_empty() && port != "自动").then_some(port))?;
                update(&|s| {
                    s.port = device.port_name.clone();
                    s.firmware = firmware.clone();
                });
                screen = Some(device);
                brightness = None;
                blanked = false;
                last_frame = None;
                if let Some(toast) = &mut player.toast {
                    toast.rendered = false;
                }
                policy_due = Instant::now();
                frame_due = Instant::now();
                player.started = Instant::now();
            }
            let screen = screen.as_mut().unwrap();
            if Instant::now() >= policy_due {
                let initial = brightness.is_none();
                let (blank, effective) = compute_screen_policy(
                    player.profile.brightness,
                    &player.settings,
                    &Local::now(),
                    None,
                    None,
                );
                let protected = blank || crate::power_events::should_blank(player.settings.follow_display);
                if player.toast.as_ref().is_some_and(|t| Instant::now() >= t.until) {
                    player.toast = None;
                    frame_due = Instant::now();
                }
                let old_index = player.idx;
                let was_waiting = player.waiting_content;
                let effective = player.display_level(ctx, protected, effective);
                let blank = effective == 0;
                if was_waiting && !blank { player.started = Instant::now(); }
                if old_index != player.idx || was_waiting != player.waiting_content {
                    update(&|s| player.publish(s));
                    last_frame = None;
                    frame_due = Instant::now();
                }
                if initial || blank != blanked || brightness != Some(effective) {
                    // A clear alone does not confirm the hardware brightness setting.
                    let level = screen.set_brightness(effective);
                    if blank || (initial && level.is_ok()) {
                        screen.clear()?;
                    }
                    level?;
                    if blank != blanked {
                        screen.invalidate_cache();
                        last_frame = None;
                        if let Some(toast) = &mut player.toast {
                            toast.rendered = false;
                        }
                        frame_due = Instant::now();
                    }
                    if initial {
                        crate::diagnostics::log(&format!("小屏已连接：{}", screen.port_name), false);
                        retry = Duration::from_secs(1);
                    }
                    brightness = Some(effective);
                    blanked = blank;
                    update(&|s| {
                        s.connected = true;
                        s.reconnecting = false;
                        s.error = None;
                        s.blanked = blank;
                        if initial || blank { s.clear_frame(); }
                        s.effective_brightness = effective;
                        s.message = if blank {
                            s.blank_message().into()
                        } else if effective < player.profile.brightness {
                            format!("护屏降亮：{effective}%")
                        } else {
                            format!("已连接 {} · {}", s.firmware, s.port)
                        };
                    });
                }
                policy_due = Instant::now() + Duration::from_secs(1);
            }
            wake = policy_due;
            if (blanked || player.locked) && player.toast.as_ref().is_some_and(|t| t.ai) {
                player.toast = None;
                frame_due = Instant::now();
            }
            if blanked {
                return Ok(());
            }

            let mut push = |canvas: Canvas2x, overlay: bool| -> Result<(), String> {
                canvas.write_rgb565(&mut wire);
                let chunks = screen.push_rgb565_frame(&wire)?;
                let frame = Arc::new(canvas);
                update(&|s| s.record_frame(&frame, overlay, chunks));
                Ok(())
            };
            if let Some(toast) = &mut player.toast {
                last_frame = None;
                if Instant::now() < toast.until {
                    if !toast.rendered {
                        push(toast.render(ctx, &theme), true)?;
                        toast.rendered = true;
                    }
                    policy_due = policy_due.min(toast.until);
                    wake = wake.min(toast.until);
                    return Ok(());
                }
                player.toast = None;
                frame_due = Instant::now();
            }
            let count = player.pages().count();
            if count == 0 {
                update(&BroadcastStatus::clear_frame);
                return Ok(());
            }
            if !player.locked && count > 1 {
                let duration = |p: &Playback| {
                    Duration::from_secs_f64(
                        p.pages().nth(p.idx).unwrap().duration.clamp(0.5, 86400.0),
                    )
                };
                if player.started.elapsed() >= duration(player) {
                    let next = player.next_available(ctx, (player.idx + 1) % count).unwrap_or(player.idx);
                    player.select(next);
                    update(&|s| player.publish(s));
                    frame_due = Instant::now();
                    last_frame = None;
                }
                let end = player.started + duration(player);
                wake = wake.min(end);
                if end.saturating_duration_since(Instant::now()) <= Duration::from_secs(2) {
                    let next = player.pages().nth((player.idx + 1) % count).unwrap();
                    match next.program.as_str() {
                        "system_monitor" => ctx.system.request_sample(
                            next.settings
                                .get("show_gpu")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(true),
                        ),
                        "now_playing" => ctx.media.request_sample(),
                        _ => {}
                    }
                }
            }
            if Instant::now() >= frame_due {
                let pg = player.pages().nth(player.idx).unwrap();
                let plan = ctx.prepare(pg, &theme, &player.settings.last_profile, true);
                if plan.key.is_none() || last_frame != plan.key {
                    push(ctx.render_prepared(pg, &theme, &plan), false)?;
                    last_frame = plan.key;
                }
                frame_due = plan.due;
            }
            wake = wake.min(frame_due);
            Ok(())
        })();
        if let Some(done) = sleep_ack {
            let _ = done.send(());
        }
        if let Err(e) = result {
            screen = None;
            update(&|s| {
                s.connected = false;
                s.clear_frame();
                s.blanked = false;
                s.reconnecting = true;
                s.error = Some(e.clone());
                s.effective_brightness = 0;
                s.message = format!("未连接，{}s 后重试：{e}", retry.as_secs());
            });
            if retry == Duration::from_secs(1) {
                #[cfg(not(test))]
                crate::log_startup_error(&format!("小屏连接失败，将自动重试：{e}"));
            }
            retry_at = Instant::now() + retry;
            retry = (retry * 2).min(Duration::from_secs(5));
            wake = retry_at;
        }
    }
    update(&|s| {
        s.running = false;
        s.no_pages = false;
        s.waiting_content = false;
        s.clear_frame();
        s.connected = false;
        s.reconnecting = false;
        s.blanked = false;
        s.locked = false;
        s.message = "轮播已停止 · 小屏保持最后一帧".into();
    });
    changed(false, false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_tracks_writes_and_ignores_scheduled_and_overlay_pages() {
        let ctx = RenderContext::new("sans".into());
        let mut profile = Profile::default();
        profile.pages[0].enabled = false;
        let first = &profile.pages[1];
        let frame = Arc::new(ctx.render_page(first, &ScreenTheme::from_id("warm", ""), ""));
        let mut player = Playback::new(profile, AppSettings::default());
        let mut status = BroadcastStatus::default();
        player.publish(&mut status);
        assert!(status.displayed_page_id.is_empty());
        status.record_frame(&frame, false, 20);
        let first_id = status.displayed_page_id.clone();
        let revision = status.frame_revision;
        assert_eq!(first_id, status.active_page_id);
        player.apply(BroadcastCmd::NextPage, &ctx);
        player.publish(&mut status);
        assert_ne!(first_id, status.active_page_id);
        assert_eq!(first_id, status.displayed_page_id);
        status.record_frame(&frame, false, 0);
        assert_eq!(status.frame_revision, revision);
        assert_eq!(status.displayed_page_id, status.active_page_id);
        status.record_frame(&frame, true, 1);
        assert_ne!(status.frame_revision, revision);
        assert!(status.overlay && status.displayed_page_id.is_empty());
        assert!(serde_json::to_value(&status).unwrap().get("frame").is_none());
        status.clear_frame();
        assert!(status.frame.is_none() && !status.overlay);
        assert_eq!(status.frame_revision, 0);
    }

    #[test]
    fn conditional_pages_and_ai_alerts_respect_locks() {
        use crate::work::Kind;
        let ctx = RenderContext::new("sans".into());
        let mut profile = Profile::default();
        profile.pages[0].program = "ai_status".into();
        profile.pages[0].settings.insert("skip_idle".into(), true.into());
        let mut player = Playback::new(profile, AppSettings::default());
        assert_eq!(player.next_available(&ctx, 0), Some(1));
        player.apply(BroadcastCmd::SetLock(true), &ctx);
        player.apply(BroadcastCmd::Ai(crate::work::Provider::Codex, Kind::Priority), &ctx);
        assert!(player.toast.is_none());
        player.apply(BroadcastCmd::SetLock(false), &ctx);
        player.apply(BroadcastCmd::Ai(crate::work::Provider::Codex, Kind::Priority), &ctx);
        let until = player.toast.as_ref().unwrap().until;
        player.apply(BroadcastCmd::Ai(crate::work::Provider::Codex, Kind::Ended), &ctx);
        assert_eq!(player.toast.as_ref().unwrap().until, until);
    }

    #[test]
    fn commands_during_retry_survive_in_order_and_stop_interrupts_wait() {
        let ctx = RenderContext::new("sans".into());
        let mut initial = Profile::default();
        initial.pages[0].enabled = false;
        let mut next = initial.clone();
        next.pages.swap(1, 2);
        next.brightness = 48;
        let mut player = Playback::new(initial, AppSettings::default());
        let (tx, rx) = mpsc::channel();
        let status = Mutex::new(BroadcastStatus::default());
        let mut attempts = 0;
        let changed: StateChanged = Arc::new(|_, _| {});
        let start = Instant::now();
        run(&mut player, &ctx, &rx, &status, &changed, |port| {
            attempts += 1;
            match attempts {
                1 => {
                    tx.send(BroadcastCmd::NextPage).unwrap();
                    tx.send(BroadcastCmd::UpdateProfile(next.clone(), "default".into())).unwrap();
                    tx.send(BroadcastCmd::SetBrightness(70)).unwrap();
                    tx.send(BroadcastCmd::SetLock(true)).unwrap();
                    tx.send(BroadcastCmd::UpdateSettings(AppSettings {
                        port: "COM999".into(),
                        ..Default::default()
                    }))
                    .unwrap();
                }
                2 => {
                    assert_eq!(port, Some("COM999"));
                    let s = status.lock().unwrap();
                    assert!(s.reconnecting && s.locked);
                    assert_eq!(s.active_index, 0);
                    assert_eq!(s.active_page_id, "media_default");
                    assert_eq!(s.brightness, 70);
                    tx.send(BroadcastCmd::PrevPage).unwrap();
                    tx.send(BroadcastCmd::Stop).unwrap();
                }
                _ => panic!("stop was lost"),
            }
            Err("simulated disconnect".into())
        });
        assert_eq!(attempts, 2);
        assert_eq!(player.idx, 2);
        assert!(!status.lock().unwrap().running);
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn empty_and_idle_pages_blank_without_changing_requested_brightness() {
        let ctx = RenderContext::new("sans".into());
        let mut profile = Profile::default();
        profile.pages.truncate(1);
        profile.pages[0].enabled = false;
        let mut player = Playback::new(profile.clone(), AppSettings::default());
        let mut status = BroadcastStatus::default();
        assert_eq!(player.display_level(&ctx, false, 100), 0);
        player.publish(&mut status);
        assert!(status.no_pages && !status.waiting_content);
        player.apply(BroadcastCmd::SetBrightness(57), &ctx);
        player.apply(BroadcastCmd::Notify {
            title:"提醒".into(), body:String::new(), badge:String::new(),
            accent:String::new(), duration_sec:5.,
        }, &ctx);
        assert_eq!(player.display_level(&ctx, false, 57), 0);
        assert!(player.toast.is_none());
        assert_eq!(player.profile.brightness, 57);
        profile.pages[0].enabled = true;
        profile.brightness = 57;
        player.apply(BroadcastCmd::UpdateProfile(profile.clone(), "default".into()), &ctx);
        assert_eq!(player.display_level(&ctx, true, 57), 0);
        assert_eq!(player.display_level(&ctx, false, 57), 57);
        profile.pages[0].program = "ai_status".into();
        profile.pages[0].settings.insert("skip_idle".into(), true.into());
        player.apply(BroadcastCmd::UpdateProfile(profile.clone(), "default".into()), &ctx);
        assert_eq!(player.display_level(&ctx, false, 57), 0);
        player.publish(&mut status);
        assert!(!status.no_pages && status.waiting_content);
        player.apply(BroadcastCmd::SelectPage(0), &ctx);
        assert_eq!(player.display_level(&ctx, false, 57), 57);
        player.apply(BroadcastCmd::SetLock(true), &ctx);
        assert_eq!(player.display_level(&ctx, false, 57), 57);
        profile.pages.clear();
        player.apply(BroadcastCmd::UpdateProfile(profile, "default".into()), &ctx);
        assert_eq!(player.display_level(&ctx, false, 57), 0);
        assert!(!player.locked);
    }

    #[test]
    #[ignore = "requires an idle D10 and STUDIO_TEST_PORT, temporarily blanks the physical display"]
    fn live_empty_rotation_and_recovery() {
        let port = std::env::var("STUDIO_TEST_PORT").expect("set the test screen's COM port");
        assert!(crate::protocol::list_ports().iter().any(|p| p.name == port && p.is_lumasync));
        let mut profile = Profile { brightness: 20, ..Profile::default() };
        profile.pages.truncate(1);
        let pg = &mut profile.pages[0];
        pg.program = "custom_card".into();
        pg.settings.clear();
        pg.settings.insert("title".into(), "小屏显示检查".into());
        pg.settings.insert("subtitle".into(), "检查结束后自动恢复轮播".into());
        pg.enabled = false;
        let handle = spawn_broadcaster(
            profile.clone(), AppSettings::default(), RenderContext::new("sans".into()),
            Some(port), Arc::default(), Arc::new(|_, _| {}),
        );
        let wait = |dark: bool, after: u64| {
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                let s = handle.snapshot();
                if s.connected && s.no_pages == dark && s.blanked == dark
                    && s.effective_brightness == if dark { 0 } else { 20 }
                    && if dark { s.frame.is_none() } else { s.updates > after && s.frame.is_some() } {
                    println!("D10 {} blank={} level={} updates={} chunks={}", s.port, s.blanked,
                        s.effective_brightness, s.updates, s.chunks);
                    return s.updates;
                }
                assert!(Instant::now() < until, "D10 transition timeout: {}", s.message);
                std::thread::sleep(Duration::from_millis(30));
            }
        };
        assert_eq!(wait(true, 0), 0);
        profile.pages[0].enabled = true;
        handle.send(BroadcastCmd::UpdateProfile(profile.clone(), "default".into()));
        let first = wait(false, 0);
        profile.pages[0].enabled = false;
        handle.send(BroadcastCmd::UpdateProfile(profile.clone(), "default".into()));
        assert_eq!(wait(true, first), first);
        handle.send(BroadcastCmd::Refresh);
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(wait(true, first), first);
        profile.pages[0].enabled = true;
        handle.send(BroadcastCmd::UpdateProfile(profile, "default".into()));
        assert!(wait(false, first) > first);
        handle.stop();
    }

    #[test]
    fn empty_profile_then_reordering_keeps_page_index_valid() {
        let ctx = RenderContext::new("sans".into());
        let mut p = Playback::new(Profile::default(), AppSettings::default());
        p.apply(BroadcastCmd::SelectPage(12), &ctx);
        let empty = Profile {
            pages: vec![],
            ..Profile::default()
        };
        p.apply(BroadcastCmd::UpdateProfile(empty, "default".into()), &ctx);
        p.apply(BroadcastCmd::PrevPage, &ctx);
        p.apply(BroadcastCmd::UpdateProfile(Profile::default(), "default".into()), &ctx);
        assert_eq!(p.idx, 0);
        p.apply(BroadcastCmd::SetBrightness(255), &ctx);
        assert_eq!(p.profile.brightness, 100);
    }
}
