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
    UpdateProfile(Profile),
    UpdateSettings(AppSettings),
    NextPage,
    PrevPage,
    SelectPage(usize),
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

#[derive(Debug, Clone, Serialize, Default)]
pub struct BroadcastStatus {
    pub running: bool,
    pub connected: bool,
    pub reconnecting: bool,
    pub blanked: bool,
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
        self.toast = None;
    }

    fn next_available(&self, ctx: &RenderContext, start: usize) -> usize {
        let count = self.pages().count();
        self.pages().cycle().skip(start).take(count).enumerate().find_map(|(offset, pg)| {
            let skip = pg.settings.get("skip_idle").and_then(|v| v.as_bool()) == Some(true);
            let idle = skip && match pg.program.as_str() {
                "todos" | "ai_status" => ctx.work.card(pg.program == "ai_status", 1, false).rows.is_empty(),
                "now_playing" => ctx.media.is_empty(),
                _ => false,
            };
            (!idle).then_some((start + offset) % count)
        }).unwrap_or(self.idx)
    }

    fn apply(&mut self, cmd: BroadcastCmd, ctx: &RenderContext) -> bool {
        match cmd {
            BroadcastCmd::Stop => return false,
            BroadcastCmd::SetBrightness(v) => self.profile.brightness = v.min(100),
            BroadcastCmd::UpdateProfile(mut p) => {
                let old = self.pages().nth(self.idx).map(|pg| pg.id.clone());
                p.brightness = p.brightness.min(100);
                self.profile = p;
                let new_index = self.pages().position(|pg| Some(&pg.id) == old.as_ref());
                match new_index {
                    Some(i) => self.idx = i,
                    None => self.select(self.idx),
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
                }
            }
            BroadcastCmd::SelectPage(i) => self.select(i),
            BroadcastCmd::SetLock(value) => {
                self.locked = value;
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
    player.idx = player.next_available(ctx, player.idx);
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
                let blank = blank || effective == 0 || crate::power_events::should_blank(player.settings.follow_display);
                let effective = if blank { 0 } else { effective };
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
                        s.effective_brightness = effective;
                        s.message = if blank {
                            "小屏已调至零亮度并清屏".into()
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

            let mut push = |canvas: Canvas2x| -> Result<(), String> {
                canvas.write_rgb565(&mut wire);
                let chunks = screen.push_rgb565_frame(&wire)?;
                update(&|s| {
                    s.renders += 1;
                    s.updates += u64::from(chunks > 0);
                    s.chunks += chunks as u64;
                });
                Ok(())
            };
            if let Some(toast) = &mut player.toast {
                last_frame = None;
                if Instant::now() < toast.until {
                    if !toast.rendered {
                        push(toast.render(ctx, &theme))?;
                        toast.rendered = true;
                    }
                    wake = wake.min(toast.until);
                    return Ok(());
                }
                player.toast = None;
                frame_due = Instant::now();
            }
            let count = player.pages().count();
            if count == 0 {
                return Ok(());
            }
            if !player.locked && count > 1 {
                let duration = |p: &Playback| {
                    Duration::from_secs_f64(
                        p.pages().nth(p.idx).unwrap().duration.clamp(0.5, 86400.0),
                    )
                };
                if player.started.elapsed() >= duration(player) {
                    let next = player.next_available(ctx, (player.idx + 1) % count);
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
                let plan = ctx.prepare(pg, &theme);
                if plan.key.is_none() || last_frame != plan.key {
                    push(ctx.render_prepared(pg, &theme, &plan))?;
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
    fn conditional_pages_and_ai_alerts_respect_locks() {
        use crate::work::Kind;
        let ctx = RenderContext::new("sans".into());
        let mut profile = Profile::default();
        profile.pages[0].program = "ai_status".into();
        profile.pages[0].settings.insert("skip_idle".into(), true.into());
        let mut player = Playback::new(profile, AppSettings::default());
        assert_eq!(player.next_available(&ctx, 0), 1);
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
                    tx.send(BroadcastCmd::UpdateProfile(next.clone())).unwrap();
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
    fn empty_profile_then_reordering_keeps_page_index_valid() {
        let ctx = RenderContext::new("sans".into());
        let mut p = Playback::new(Profile::default(), AppSettings::default());
        p.apply(BroadcastCmd::SelectPage(12), &ctx);
        let empty = Profile {
            pages: vec![],
            ..Profile::default()
        };
        p.apply(BroadcastCmd::UpdateProfile(empty), &ctx);
        p.apply(BroadcastCmd::PrevPage, &ctx);
        p.apply(BroadcastCmd::UpdateProfile(Profile::default()), &ctx);
        assert_eq!(p.idx, 0);
        p.apply(BroadcastCmd::SetBrightness(255), &ctx);
        assert_eq!(p.profile.brightness, 100);
    }
}
