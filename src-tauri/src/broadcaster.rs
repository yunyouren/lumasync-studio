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
    ProgramAction { page_id: String, action: String },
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

pub fn spawn_broadcaster(
    initial_profile: Profile,
    initial_settings: AppSettings,
    ctx: Arc<RenderContext>,
    explicit_port: Option<String>,
    shared_status: Arc<Mutex<BroadcastStatus>>,
) -> BroadcastHandle {
    let (tx, rx): (Sender<BroadcastCmd>, Receiver<BroadcastCmd>) = mpsc::channel();
    let st_bg = Arc::clone(&shared_status);

    let join = std::thread::Builder::new()
        .name("lumasync-broadcast".into())
        .spawn(move || {
            let mut profile = initial_profile;
            let mut settings = initial_settings;
            let mut base_brightness = profile.brightness.min(100);
            let mut locked = false;
            let mut idx = 0usize;
            let mut backoff = 1.0f64;
            let mut stop = false;
            let mut toast_until: Option<(Instant, Option<RgbaImage>, Option<(String, String, String, String)>, bool)> = None;

            let update_st = |f: &dyn Fn(&mut BroadcastStatus)| {
                if let Ok(mut g) = st_bg.lock() {
                    f(&mut g);
                }
            };
            update_st(&|s| {
                s.running = true;
                s.connected = false;
                s.reconnecting = false;
                s.brightness = base_brightness;
                s.message = "正在连接小屏…".into();
                s.error = None;
                s.renders = 0;
                s.updates = 0;
                s.chunks = 0;
            });

            while !stop {
                let port_opt = explicit_port
                    .as_deref()
                    .filter(|s| !s.trim().is_empty() && *s != "自动")
                    .or_else(|| {
                        let p = settings.port.trim();
                        if p.is_empty() || p == "自动" { None } else { Some(p) }
                    });

                match LumasyncScreen::open(port_opt).and_then(|mut scr| {
                    let fw = scr.handshake()?;
                    Ok((scr, fw))
                }) {
                    Ok((mut screen, firmware)) => {
                        crate::log_startup_error(&format!("小屏已连接：{}", screen.port_name));
                        backoff = 1.0;
                        let theme_now = ScreenTheme::from_id(&settings.theme, &settings.wallpaper_path);
                        let (mut blanked, eff) = compute_screen_policy(
                            base_brightness,
                            &settings,
                            &Local::now(),
                            None,
                            None,
                        );
                        let mut applied_bright = eff;
                        if blanked {
                            let _ = screen.clear();
                            applied_bright = 0;
                        } else {
                            let _ = screen.set_brightness(eff);
                            let _ = screen.clear();
                        }
                        update_st(&|s| {
                            s.connected = true;
                            s.reconnecting = false;
                            s.blanked = blanked;
                            s.port = screen.port_name.clone();
                            s.firmware = firmware.clone();
                            s.brightness = base_brightness;
                            s.effective_brightness = applied_bright;
                            s.message = format!("已连接 {firmware} · {}", screen.port_name);
                            s.error = None;
                        });

                        let mut page_started = Instant::now();
                        let mut next_due = Instant::now();
                        let mut last_policy_check = Instant::now();
                        let mut current_theme = theme_now;

                        let mut last_frame = None;
                        let mut wake = Instant::now();
                        while !stop {
                            // Commands interrupt the wait immediately, even on static pages.
                            let pending = match rx.recv_timeout(wake.saturating_duration_since(Instant::now())) {
                                Ok(cmd) => Some(cmd),
                                Err(mpsc::RecvTimeoutError::Timeout) => None,
                                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                            };
                            for cmd in pending.into_iter().chain(rx.try_iter()) {
                                last_frame = None;
                                match cmd {
                                    BroadcastCmd::Stop => {
                                        stop = true;
                                        break;
                                    }
                                    BroadcastCmd::SetBrightness(v) => {
                                        base_brightness = v.min(100);
                                        profile.brightness = base_brightness;
                                        last_policy_check = Instant::now() - Duration::from_secs(5);
                                        if !blanked {
                                            if screen.set_brightness(base_brightness).is_err() {
                                                break;
                                            }
                                            applied_bright = base_brightness;
                                        }
                                        update_st(&|s| {
                                            s.brightness = base_brightness;
                                            s.effective_brightness = applied_bright;
                                            s.message = format!("亮度已更新：{base_brightness}%");
                                        });
                                    }
                                    BroadcastCmd::UpdateProfile(p) => {
                                        let enabled_old = profile
                                            .pages
                                            .iter()
                                            .filter(|pg| pg.enabled)
                                            .nth(idx)
                                            .map(|pg| pg.id.clone());
                                        profile = p;
                                        base_brightness = profile.brightness.min(100);
                                        let enabled: Vec<_> =
                                            profile.pages.iter().filter(|pg| pg.enabled).collect();
                                        if let Some(old_id) = enabled_old {
                                            if let Some(pos) = enabled.iter().position(|pg| pg.id == old_id) {
                                                idx = pos;
                                            } else if !enabled.is_empty() {
                                                idx = idx.min(enabled.len() - 1);
                                            }
                                        }
                                        screen.invalidate_cache();
                                        next_due = Instant::now();
                                    }
                                    BroadcastCmd::UpdateSettings(new_s) => {
                                        settings = new_s;
                                        ctx.set_clock_font(&settings.clock_font);
                                        current_theme = ScreenTheme::from_id(
                                            &settings.theme,
                                            &settings.wallpaper_path,
                                        );
                                        screen.invalidate_cache();
                                        last_policy_check = Instant::now() - Duration::from_secs(5);
                                        next_due = Instant::now();
                                    }
                                    BroadcastCmd::NextPage => {
                                        let count = profile.pages.iter().filter(|p| p.enabled).count();
                                        if count > 0 {
                                            idx = (idx + 1) % count;
                                            page_started = Instant::now();
                                            next_due = Instant::now();
                                            toast_until = None;
                                        }
                                    }
                                    BroadcastCmd::PrevPage => {
                                        let count = profile.pages.iter().filter(|p| p.enabled).count();
                                        if count > 0 {
                                            idx = if idx == 0 { count - 1 } else { idx - 1 };
                                            page_started = Instant::now();
                                            next_due = Instant::now();
                                            toast_until = None;
                                        }
                                    }
                                    BroadcastCmd::SelectPage(i) => {
                                        let count = profile.pages.iter().filter(|p| p.enabled).count();
                                        if count > 0 {
                                            idx = i.min(count - 1);
                                            page_started = Instant::now();
                                            next_due = Instant::now();
                                            toast_until = None;
                                        }
                                    }
                                    BroadcastCmd::SetLock(l) => {
                                        locked = l;
                                        page_started = Instant::now();
                                        update_st(&|s| s.locked = locked);
                                    }
                                    BroadcastCmd::ProgramAction { page_id, action } => {
                                        if let Some(pg) = profile.pages.iter().find(|p| p.id == page_id) {
                                            ctx.focus_action(pg, &action);
                                            next_due = Instant::now();
                                        }
                                    }
                                    BroadcastCmd::Notify { title, body, badge, accent, duration_sec } => {
                                        let until = Instant::now() + Duration::from_secs_f64(duration_sec.clamp(1.0, 120.0));
                                        toast_until = Some((until, None, Some((title, body, badge, accent)), false));
                                        next_due = Instant::now();
                                    }
                                    BroadcastCmd::PushImage { image, duration_sec } => {
                                        let until = Instant::now() + Duration::from_secs_f64(duration_sec.clamp(1.0, 120.0));
                                        toast_until = Some((until, Some(image), None, false));
                                        next_due = Instant::now();
                                    }
                                }
                            }
                            if stop {
                                break;
                            }

                            // Screen protection policy (~1 Hz)
                            if last_policy_check.elapsed() >= Duration::from_secs(1) {
                                last_policy_check = Instant::now();
                                let (should_blank, eff_b) = compute_screen_policy(
                                    base_brightness,
                                    &settings,
                                    &Local::now(),
                                    None,
                                    None,
                                );
                                if should_blank && !blanked {
                                    if screen.clear().is_err() {
                                        break;
                                    }
                                    blanked = true;
                                    applied_bright = 0;
                                    update_st(&|s| {
                                        s.blanked = true;
                                        s.effective_brightness = 0;
                                        s.message = "锁屏保护：已熄屏".into();
                                    });
                                } else if !should_blank && blanked {
                                    blanked = false;
                                    if screen.set_brightness(eff_b).is_err() {
                                        break;
                                    }
                                    applied_bright = eff_b;
                                    screen.invalidate_cache();
                                    next_due = Instant::now();
                                    update_st(&|s| {
                                        s.blanked = false;
                                        s.effective_brightness = eff_b;
                                        s.message = format!("已恢复小屏显示 ({eff_b}%)");
                                    });
                                } else if !should_blank && eff_b != applied_bright {
                                    if screen.set_brightness(eff_b).is_err() {
                                        break;
                                    }
                                    applied_bright = eff_b;
                                    update_st(&|s| {
                                        s.effective_brightness = eff_b;
                                        s.message = if eff_b < base_brightness {
                                            format!("护屏降亮：{eff_b}%")
                                        } else {
                                            format!("已恢复亮度：{eff_b}%")
                                        };
                                    });
                                }
                            }

                            if blanked {
                                last_frame = None;
                                wake = last_policy_check + Duration::from_secs(1);
                                continue;
                            }

                            // Clear expired toast
                            if let Some((until, _, _, _)) = toast_until.as_ref() {
                                if Instant::now() >= *until {
                                    toast_until = None;
                                    screen.invalidate_cache();
                                    next_due = Instant::now();
                                }
                            }

                            let enabled: Vec<_> =
                                profile.pages.iter().filter(|p| p.enabled).collect();
                            wake = last_policy_check + Duration::from_secs(1);
                            if let Some((until, ..)) = &toast_until {
                                last_frame = None;
                                wake = wake.min(*until);
                            }
                            if !enabled.is_empty() {
                                if idx >= enabled.len() {
                                    idx = 0;
                                }
                                let dur = Duration::from_secs_f64(enabled[idx].duration.max(0.5));
                                if toast_until.is_none()
                                    && !locked
                                    && enabled.len() > 1
                                    && page_started.elapsed() >= dur
                                {
                                    last_frame = None;
                                    idx = (idx + 1) % enabled.len();
                                    page_started = Instant::now();
                                    next_due = Instant::now();
                                }
                            }

                            if !locked && enabled.len() > 1 && toast_until.is_none() {
                                let end = page_started + Duration::from_secs_f64(enabled[idx].duration.max(0.5));
                                wake = wake.min(end);
                                if end.saturating_duration_since(Instant::now()) <= Duration::from_secs(2) {
                                    match enabled[(idx + 1) % enabled.len()].program.as_str() {
                                        "system_monitor" => ctx.system.request_sample(),
                                        "now_playing" => ctx.media.request_sample(),
                                        _ => {}
                                    }
                                }
                            }
                            if Instant::now() >= next_due {
                                let render_res: Option<(Canvas2x, f64, String, String)> =
                                    if let Some((_, ref img_opt, ref txt_opt, ref mut rendered)) = toast_until {
                                        if !*rendered {
                                            *rendered = true;
                                            let c = if let Some(img) = img_opt {
                                                let mut cv = Canvas2x::new(Arc::clone(&ctx.fonts));
                                                cv.fill_theme_bg(&current_theme);
                                                cv.blit_rgba_cover(img, 0.0, 0.0, 428.0, 140.0, 0.0);
                                                cv
                                            } else if let Some((t, b, bd, ac)) = txt_opt {
                                                render_notification_card(
                                                    Arc::clone(&ctx.fonts),
                                                    &current_theme,
                                                    t,
                                                    b,
                                                    bd,
                                                    ac,
                                                )
                                            } else {
                                                Canvas2x::new(Arc::clone(&ctx.fonts))
                                            };
                                            Some((c, 0.2, "toast".into(), "通知插播".into()))
                                        } else {
                                            None
                                        }
                                    } else if let Some(pg) = enabled.get(idx) {
                                        let interval = ctx.refresh_interval_for(&pg.program);
                                        let key = ctx.frame_key(pg, &current_theme);
                                        if key.is_some() && last_frame == key {
                                            next_due = Instant::now() + Duration::from_secs_f64(interval);
                                            wake = wake.min(next_due);
                                            continue;
                                        }
                                        last_frame = key;
                                        let cv = ctx.render_page(pg, &current_theme);
                                        Some((cv, interval, pg.id.clone(), pg.name.clone()))
                                    } else {
                                        None
                                    };

                                if let Some((canvas, interval, pid, pname)) = render_res {
                                    let rgb = canvas.to_rgb888();
                                    match screen.push_rgb888(&rgb) {
                                        Ok(changed) => {
                                            update_st(&|s| {
                                                s.renders += 1;
                                                if changed > 0 {
                                                    s.updates += 1;
                                                    s.chunks += changed as u64;
                                                }
                                                if pid != "toast" {
                                                    s.active_index = idx;
                                                    s.active_page_id = pid.clone();
                                                    s.active_page_name = pname.clone();
                                                }
                                                s.locked = locked;
                                            });
                                        }
                                        Err(e) => {
                                            update_st(&|s| {
                                                s.connected = false;
                                                s.reconnecting = true;
                                                s.error = Some(e.clone());
                                                s.message = format!("连接断开，{backoff:.0}s 后重试…");
                                            });
                                            break;
                                        }
                                    }
                                    next_due = Instant::now() + Duration::from_secs_f64(interval.max(0.03));
                                } else {
                                    next_due = Instant::now() + Duration::from_millis(120);
                                }
                            }

                            if toast_until.is_none() && !enabled.is_empty() {
                                wake = wake.min(next_due);
                            }
                        }
                    }
                    Err(e) => {
                        if stop {
                            break;
                        }
                        update_st(&|s| {
                            s.connected = false;
                            s.reconnecting = true;
                            s.error = Some(e.clone());
                            s.message = format!("未连接，{backoff:.0}s 后重试：{e}");
                        });
                        if backoff == 1.0 {
                            crate::log_startup_error(&format!("小屏连接失败，将自动重试：{e}"));
                        }
                        let deadline = Instant::now() + Duration::from_secs_f64(backoff);
                        while Instant::now() < deadline && !stop {
                            if let Ok(BroadcastCmd::Stop) = rx.try_recv() {
                                stop = true;
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        backoff = (backoff * 2.0).min(5.0);
                    }
                }
            }

            update_st(&|s| {
                s.running = false;
                s.connected = false;
                s.reconnecting = false;
                s.blanked = false;
                s.message = "轮播已停止 · 小屏保持最后一帧".into();
            });
        })
        .expect("spawn broadcast thread");

    BroadcastHandle {
        tx,
        status: shared_status,
        join: Some(join),
    }
}
