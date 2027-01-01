//! 10 native 2× antialiased content programs + external JSON/PNG plugin bridge.

use crate::canvas::{render_error_card, render_notification_card, Canvas2x, FontBank, FontRole};
use crate::settings::{app_root, user_plugins_dir, ProfilePage};
use crate::telemetry::{MediaTelemetry, SystemTelemetry, WeatherSnapshot, WeatherTelemetry};
use crate::theme::{parse_hex_color, Rgba, ScreenTheme};
use chrono::{Datelike, Local, NaiveDateTime, Timelike, Weekday};
use image::RgbaImage;
use crate::gallery;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldDef {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: String, // text|multiline|int|float|bool|choice|color|path
    #[serde(default)]
    pub default: Value,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub help: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgramSchema {
    pub type_id: String,
    pub name: String,
    pub category: String,
    pub version: String,
    pub author: String,
    pub description: String,
    #[serde(default = "default_refresh")]
    pub refresh_interval: f64,
    #[serde(default)]
    pub fields: Vec<FieldDef>,
    #[serde(default)]
    pub source: String,
}

fn default_refresh() -> f64 {
    0.25
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExternalPluginManifest {
    pub type_id: String,
    pub name: String,
    #[serde(default = "default_cat")]
    pub category: String,
    #[serde(default = "default_ver")]
    pub version: String,
    #[serde(default = "default_author")]
    pub author: String,
    #[serde(default)]
    pub description: String,
    pub command: String,
    #[serde(default = "default_output")]
    pub output: String, // "json" | "png"
    #[serde(default = "default_ext_refresh")]
    pub refresh_interval: f64,
    #[serde(default)]
    pub fields: Vec<FieldDef>,
}

fn default_cat() -> String {
    "插件".into()
}
fn default_ver() -> String {
    "1.0".into()
}
fn default_author() -> String {
    "User".into()
}
fn default_output() -> String {
    "json".into()
}
fn default_ext_refresh() -> f64 {
    2.0
}

fn field(key: &str, label: &str, kind: &str, default: Value, help: &str) -> FieldDef {
    FieldDef {
        key: key.into(),
        label: label.into(),
        kind: kind.into(),
        default,
        min: None,
        max: None,
        choices: Vec::new(),
        help: help.into(),
    }
}

fn builtin_schema(id: &str) -> Option<&'static ProgramSchema> {
    static SCHEMAS: std::sync::OnceLock<Vec<ProgramSchema>> = std::sync::OnceLock::new();
    SCHEMAS.get_or_init(builtin_schemas).iter().find(|s| s.type_id == id)
}

impl FieldDef {
    fn number(&self, raw: Option<&Value>) -> f64 {
        let value = raw.and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok()))
            .filter(|x| x.is_finite()).unwrap_or_else(|| self.default.as_f64().unwrap_or(0.));
        let value = if self.kind == "int" { value.round() } else { value };
        value.clamp(self.min.unwrap_or(f64::MIN), self.max.unwrap_or(f64::MAX))
    }
}

// Share bounds with the editor schema and the renderer. Keep absent values
// implicit and do not rewrite external plugins' fields or unknown settings.
pub(crate) fn normalize_fields(page: &mut ProfilePage) {
    let Some(schema) = builtin_schema(&page.program) else { return };
    // Older copies of the bundled showcase used these alternate keys.
    let alias = match page.program.as_str() {
        "countdown" => Some(("finished", "done_text")),
        "custom_card" => Some(("eyebrow", "badge")),
        "gallery" => Some(("interval_sec", "interval")),
        _ => None,
    };
    if let Some((old, new)) = alias {
        if let Some(value) = page.settings.remove(old) {
            page.settings.entry(new).or_insert(value);
        }
    }
    for field in &schema.fields {
        if !matches!(field.kind.as_str(), "float" | "int") { continue; }
        if let Some(raw) = page.settings.get_mut(&field.key) {
            let value = field.number(Some(raw));
            *raw = if field.kind == "int" { Value::from(value as i64) } else { Value::from(value) };
        }
    }
}

fn number(program: &str, s: &Map<String, Value>, key: &str) -> f64 {
    let field = builtin_schema(program).unwrap().fields.iter().find(|f| f.key == key).unwrap();
    field.number(s.get(key))
}

fn next_new_year(now: NaiveDateTime) -> String {
    format!("{}-01-01 00:00", now.year() + 1)
}

pub fn builtin_schemas() -> Vec<ProgramSchema> {
    vec![
        ProgramSchema {
            type_id: "clock_weather".into(),
            name: "智能时钟 · 天气".into(),
            category: "时间".into(),
            version: "3.0".into(),
            author: "Lumasync Studio".into(),
            description: "2× 抗锯齿大号时钟（支持几何/等宽/翻页三种风格）、日期星期、城市天气与高低温。".into(),
            refresh_interval: 0.1,
            fields: vec![
                field("label", "顶部标签", "text", Value::String("LUMASYNC HUB".into()), "顶部小徽章文字"),
                field("city", "天气城市", "text", Value::String("南京栖霞".into()), "区县名自动回退到上级城市"),
                field("show_seconds", "显示秒数", "bool", Value::Bool(true), ""),
            ],
            source: "内置 (Rust)".into(),
        },
        ProgramSchema {
            type_id: "system_monitor".into(),
            name: "系统监控".into(),
            category: "电脑".into(),
            version: "3.0".into(),
            author: "Lumasync Studio".into(),
            description: "CPU 占用及估算平均频率、NVIDIA 显卡、物理内存、C 盘容量和物理网卡收发速度。".into(),
            refresh_interval: 0.35,
            fields: vec![
                field("show_gpu", "显示 GPU 占用与温度（NVIDIA）", "bool", Value::Bool(true), ""),
            ],
            source: "内置 (Rust)".into(),
        },
        ProgramSchema {
            type_id: "now_playing".into(),
            name: "正在播放 · 歌词".into(),
            category: "媒体".into(),
            version: "3.0".into(),
            author: "Lumasync Studio".into(),
            description: "显示封面和歌曲信息。播放器提供时间轴时可显示进度和同步歌词。".into(),
            refresh_interval: 0.25,
            fields: vec![
                field("skip_idle", "无媒体时跳过", "bool", Value::Bool(false), ""),
                field("lyrics", "启用同步歌词（LRCLIB）", "bool", Value::Bool(true), ""),
            ],
            source: "内置 (Rust)".into(),
        },
        ProgramSchema {
            type_id: "focus_timer".into(),
            name: "专注番茄钟".into(),
            category: "效率".into(),
            version: "3.0".into(),
            author: "Lumasync Studio".into(),
            description: "圆环进度、轮次与任务名称；支持暂停/继续、重置与跳过阶段。".into(),
            refresh_interval: 1.0,
            fields: vec![
                FieldDef {
                    key: "focus_minutes".into(),
                    label: "专注时长（分钟）".into(),
                    kind: "float".into(),
                    default: Value::from(25.0),
                    min: Some(1.0),
                    max: Some(240.0),
                    choices: vec![],
                    help: "".into(),
                },
                FieldDef {
                    key: "break_minutes".into(),
                    label: "休息时长（分钟）".into(),
                    kind: "float".into(),
                    default: Value::from(5.0),
                    min: Some(0.0),
                    max: Some(120.0),
                    choices: vec![],
                    help: "".into(),
                },
                field("task", "任务名称", "text", Value::String("专注工作".into()), ""),
            ],
            source: "内置 (Rust)".into(),
        },
        ProgramSchema {
            type_id: "countdown".into(),
            name: "纪念日 / 倒计时".into(),
            category: "时间".into(),
            version: "3.0".into(),
            author: "Lumasync Studio".into(),
            description: "倒数任意目标时间（YYYY-MM-DD HH:MM），自动按天/时/分/秒呈现。".into(),
            refresh_interval: 0.5,
            fields: vec![
                field("title", "事件标题", "text", Value::String("跨年倒计时".into()), ""),
                field("target", "目标时间", "text", Value::String(next_new_year(Local::now().naive_local())), "格式：YYYY-MM-DD HH:MM"),
                field("done_text", "到达提示", "text", Value::String("目标时刻已到达".into()), ""),
                field("accent", "强调色", "color", Value::String("#ff7a1a".into()), ""),
            ],
            source: "内置 (Rust)".into(),
        },
        ProgramSchema {
            type_id: "ticker".into(),
            name: "滚动字幕 / 跑马灯".into(),
            category: "文字".into(),
            version: "3.0".into(),
            author: "Lumasync Studio".into(),
            description: "2× 超采样平滑跑马灯，支持任意中英文消息与自定义颜色/速度。".into(),
            refresh_interval: 0.035,
            fields: vec![
                field("text", "滚动文本", "multiline", Value::String("LUMASYNC STUDIO v3 · RUST + TAURI · 428×140".into()), ""),
                FieldDef {
                    key: "size".into(),
                    label: "字号".into(),
                    kind: "int".into(),
                    default: Value::from(34),
                    min: Some(18.0),
                    max: Some(64.0),
                    choices: vec![],
                    help: "".into(),
                },
                FieldDef {
                    key: "speed".into(),
                    label: "速度（px/s）".into(),
                    kind: "float".into(),
                    default: Value::from(36.0),
                    min: Some(8.0),
                    max: Some(160.0),
                    choices: vec![],
                    help: "".into(),
                },
                field("accent", "强调色", "color", Value::String("#ff7a1a".into()), ""),
            ],
            source: "内置 (Rust)".into(),
        },
        ProgramSchema {
            type_id: "custom_card".into(),
            name: "自定义文字卡片".into(),
            category: "文字".into(),
            version: "3.0".into(),
            author: "Lumasync Studio".into(),
            description: "极简徽章 + 大标题 + 副标题卡片，适合展示座右铭、提醒或状态看板。".into(),
            refresh_interval: 1.0,
            fields: vec![
                field("badge", "顶部徽章", "text", Value::String("STUDIO CARD".into()), ""),
                field("title", "大标题", "text", Value::String("保持专注，享受创造".into()), ""),
                field("subtitle", "副标题", "text", Value::String("Lumasync Studio · 工业极简桌面副屏".into()), ""),
                field("accent", "强调色", "color", Value::String("#38d9ff".into()), ""),
            ],
            source: "内置 (Rust)".into(),
        },
        ProgramSchema {
            type_id: "todos".into(),
            name: "待办清单".into(),
            category: "效率".into(),
            version: "1.0".into(),
            author: "Lumasync Studio".into(),
            description: "所有方案共用本机清单，回车或 Ctrl+S 确认待办。".into(),
            refresh_interval: 3600.,
            fields: vec![
                FieldDef { choices: vec!["1".into(), "2".into(), "3".into()], ..field("rows", "显示条数", "choice", Value::from("3"), "") },
                field("progress", "显示完成进度", "bool", Value::Bool(true), ""),
                field("skip_idle", "无待办时跳过", "bool", Value::Bool(false), ""),
            ],
            source: "内置 (Rust)".into(),
        },
        ProgramSchema {
            type_id: "ai_status".into(),
            name: "AI 工作状态".into(),
            category: "效率".into(),
            version: "1.0".into(),
            author: "Lumasync Studio".into(),
            description: "汇总 Codex、Gemini CLI 和 Antigravity 工作状态与用时。".into(),
            refresh_interval: 60.,
            fields: vec![
                field("alerts", "请求授权时插播", "bool", Value::Bool(true), ""),
                field("end_alerts", "本轮结束时插播", "bool", Value::Bool(true), ""),
                field("skip_idle", "无活动会话时跳过", "bool", Value::Bool(false), ""),
            ],
            source: "内置 (Rust)".into(),
        },
        ProgramSchema {
            type_id: "gallery".into(),
            name: "相册 / 图片轮播".into(),
            category: "图片".into(),
            version: "3.0".into(),
            author: "Lumasync Studio".into(),
            description: "支持单张图片或整个文件夹自动轮播（PNG/JPG/WebP/GIF/BMP），可选 contain/cover 适配。".into(),
            refresh_interval: 0.1,
            fields: vec![
                field("path", "图片或文件夹路径", "path", Value::String("demo_poster.png".into()), "相对路径基于数据目录，便携版为 data"),
                FieldDef {
                    key: "interval".into(),
                    label: "每张停留（秒）".into(),
                    kind: "float".into(),
                    default: Value::from(5.0),
                    min: Some(1.0),
                    max: Some(120.0),
                    choices: vec![],
                    help: "".into(),
                },
                FieldDef {
                    key: "fit".into(),
                    label: "缩放模式".into(),
                    kind: "choice".into(),
                    default: Value::String("cover".into()),
                    min: None,
                    max: None,
                    choices: vec!["cover".into(), "contain".into()],
                    help: "".into(),
                },
            ],
            source: "内置 (Rust)".into(),
        },
    ]
}

// ---------------------------------------------------------------------------
// Focus timer state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct FocusState {
    pub started_at: Instant,
    pub paused: bool,
    pub paused_elapsed: f64,
}

impl Default for FocusState {
    fn default() -> Self {
        Self {
            started_at: Instant::now(),
            paused: false,
            paused_elapsed: 0.0,
        }
    }
}

impl FocusState {
    pub fn elapsed(&self) -> f64 {
        self.paused_elapsed + if self.paused { 0.0 } else { self.started_at.elapsed().as_secs_f64() }
    }

    pub fn control(&mut self, action: &str, focus_sec: f64, break_sec: f64) {
        match action {
            "pause" => {
                if !self.paused {
                    self.paused_elapsed = self.elapsed();
                    self.paused = true;
                }
            }
            "resume" => {
                if self.paused {
                    self.started_at = Instant::now();
                    self.paused = false;
                }
            }
            "toggle_pause" => {
                if self.paused {
                    self.control("resume", focus_sec, break_sec);
                } else {
                    self.control("pause", focus_sec, break_sec);
                }
            }
            "reset" => {
                self.paused_elapsed = 0.0;
                self.started_at = Instant::now();
            }
            "skip" => {
                let cycle = (focus_sec + break_sec).max(1.0);
                let elapsed = self.elapsed();
                let round_idx = (elapsed / cycle).floor();
                let inside = elapsed % cycle;
                let next_elapsed = if break_sec > 0.0 && inside < focus_sec {
                    round_idx * cycle + focus_sec
                } else {
                    (round_idx + 1.0) * cycle
                };
                self.paused_elapsed = next_elapsed;
                self.started_at = Instant::now();
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// External plugin cache
// ---------------------------------------------------------------------------

enum ExtResult {
    Png(RgbaImage),
    Card {
        badge: String,
        title: String,
        body: String,
        accent: String,
    },
    Error(String),
}

struct ExtEntry {
    last_spawn: Instant,
    busy: bool,
    result: Option<ExtResult>,
}

// ---------------------------------------------------------------------------
// Render context
// ---------------------------------------------------------------------------

type ClockSnapshot = (NaiveDateTime, String, WeatherSnapshot);

// Only skip frames whose entire visible input can be compared cheaply.
#[derive(PartialEq)]
pub struct FrameKey {
    work: Option<crate::work::Card>,
    program: String,
    settings: Map<String, Value>,
    theme: String,
    system: Option<(NaiveDateTime, crate::telemetry::SystemSnapshot)>,
    focus: Option<(u64, bool)>,
    photo: Option<(u64, usize)>,
    wallpaper: Option<(String, Option<gallery::Version>)>,
    clock: Option<ClockSnapshot>,
}

pub struct FramePlan {
    pub key: Option<FrameKey>,
    pub due: Instant,
    photo: Option<gallery::Sample>,
}

fn next_tick(now: NaiveDateTime, seconds: bool) -> Duration {
    let remaining = if seconds { 1 } else { 60 - now.second() };
    Duration::from_secs(remaining as u64).saturating_sub(Duration::from_nanos(now.nanosecond() as u64))
}

pub struct RenderContext {
    pub work: crate::work::Work,
    pub fonts: Arc<FontBank>,
    pub system: Arc<SystemTelemetry>,
    pub weather: Arc<WeatherTelemetry>,
    pub media: Arc<MediaTelemetry>,
    pub clock_font: Mutex<String>,
    pub started_at: Instant,
    focus_map: Mutex<HashMap<String, HashMap<String, FocusState>>>,
    gallery: Mutex<gallery::Gallery>,
    ext_manifests: Mutex<HashMap<String, ExternalPluginManifest>>,
    ext_cache: Arc<Mutex<HashMap<String, ExtEntry>>>,
}

impl RenderContext {
    pub fn new(clock_font: String) -> Arc<Self> {
        let ctx = Arc::new(Self {
            work: Default::default(),
            fonts: FontBank::load(),
            system: SystemTelemetry::start(),
            weather: WeatherTelemetry::new(),
            media: MediaTelemetry::start(),
            clock_font: Mutex::new(clock_font),
            started_at: Instant::now(),
            focus_map: Mutex::new(HashMap::new()),
            gallery: Mutex::new(gallery::Gallery::default()),
            ext_manifests: Mutex::new(HashMap::new()),
            ext_cache: Arc::new(Mutex::new(HashMap::new())),
        });
        ctx.rescan_external_plugins();
        ctx
    }

    pub fn set_clock_font(&self, style: &str) {
        if let Ok(mut g) = self.clock_font.lock() {
            *g = style.to_string();
        }
    }

    pub fn rescan_external_plugins(&self) -> (usize, Vec<String>) {
        let mut found = HashMap::new();
        let mut errors = Vec::new();
        let dir = user_plugins_dir();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                match std::fs::read_to_string(&path)
                    .map_err(|e| e.to_string())
                    .and_then(|s| serde_json::from_str::<ExternalPluginManifest>(&s).map_err(|e| e.to_string()))
                {
                    Ok(m) => {
                        if m.type_id.trim().is_empty() || m.command.trim().is_empty() {
                            errors.push(format!("{}: 缺少 type_id 或 command", path.display()));
                        } else {
                            found.insert(m.type_id.clone(), m);
                        }
                    }
                    Err(e) => errors.push(format!("{}: {e}", path.file_name().unwrap_or_default().to_string_lossy())),
                }
            }
        }
        let count = found.len();
        if let Ok(mut g) = self.ext_manifests.lock() {
            *g = found;
        }
        (count, errors)
    }

    pub fn all_schemas(&self) -> Vec<ProgramSchema> {
        let mut out = builtin_schemas();
        if let Ok(g) = self.ext_manifests.lock() {
            let mut exts: Vec<_> = g.values().cloned().collect();
            exts.sort_by(|a, b| a.name.cmp(&b.name));
            for m in exts {
                out.push(ProgramSchema {
                    type_id: m.type_id,
                    name: m.name,
                    category: m.category,
                    version: m.version,
                    author: m.author,
                    description: m.description,
                    refresh_interval: m.refresh_interval.max(0.5),
                    fields: m.fields,
                    source: format!("外部插件 ({})", m.command),
                });
            }
        }
        out
    }

    pub fn refresh_interval_for(&self, type_id: &str) -> f64 {
        if let Some(s) = builtin_schema(type_id) {
            return s.refresh_interval;
        }
        if let Ok(g) = self.ext_manifests.lock() {
            if let Some(m) = g.get(type_id) {
                return m.refresh_interval.max(0.5);
            }
        }
        0.25
    }

    pub fn move_timers(&self, old: &str, target: Option<&str>) {
        let mut timers = self.focus_map.lock().unwrap();
        let old_timers = timers.remove(old);
        if let (Some(target), Some(entries)) = (target, old_timers) {
            timers.insert(target.to_owned(), entries);
        }
    }

    pub fn focus_action(&self, stem: &str, page: &ProfilePage, action: &str) {
        if page.program != "focus_timer" { return; }
        let focus_sec = number("focus_timer", &page.settings, "focus_minutes") * 60.0;
        let break_sec = number("focus_timer", &page.settings, "break_minutes") * 60.0;
        if let Ok(mut map) = self.focus_map.lock() {
            let st = map.entry(stem.to_owned()).or_default().entry(page.id.clone()).or_default();
            st.control(action, focus_sec, break_sec);
        }
    }

    pub fn prepare(&self, page: &ProfilePage, theme: &ScreenTheme, stem: &str, playing: bool) -> FramePlan {
        let start = Instant::now();
        let mut due = start + Duration::from_secs_f64(self.refresh_interval_for(&page.program).clamp(0.01, 86400.0));
        let mut system = None;
        let mut photo = None;
        let mut clock = None;
        let mut focus = None;
        let mut work = None;
        let stable = match page.program.as_str() {
            "todos" | "ai_status" => {
                let rows = get_str(&page.settings, "rows", "3").parse::<usize>().unwrap_or(3).clamp(1, 3);
                work = Some(self.work.card(page.program == "ai_status", rows, get_bool(&page.settings, "progress", true)));
                true
            }
            "gallery" => {
                let path = get_str(&page.settings, "path", "demo_poster.png");
                let interval = number("gallery", &page.settings, "interval");
                let sample = self.gallery.lock().unwrap().sample(&crate::settings::media_path(&path), self.started_at, interval);
                due = sample.due;
                photo = Some(sample);
                true
            }
            "system_monitor" => {
                let time = Local::now().naive_local().with_nanosecond(0).unwrap();
                let gpu = get_bool(&page.settings, "show_gpu", true);
                system = Some((time, self.system.snapshot(gpu)));
                true
            }
            "focus_timer" => {
                let mut timers = self.focus_map.lock().unwrap();
                // Merely opening a profile, including its disabled pages, must
                // not start a timer. Preview reads an existing timer if present.
                let timer = if playing && page.enabled {
                    Some(&*timers.entry(stem.to_owned()).or_default().entry(page.id.clone()).or_default())
                } else {
                    timers.get(stem).and_then(|pages| pages.get(&page.id))
                };
                focus = Some(if let Some(timer) = timer {
                    let elapsed = timer.elapsed();
                    if !timer.paused {
                        due = timer.started_at + Duration::from_secs_f64(elapsed.floor() + 1. - timer.paused_elapsed);
                    }
                    (elapsed.floor() as u64, timer.paused)
                } else { (0, false) });
                true
            }
            "custom_card" => true,
            "now_playing" => self.media.is_empty(),
            "clock_weather" => {
                let now = Local::now().naive_local();
                let seconds = get_bool(&page.settings, "show_seconds", true);
                due = start + next_tick(now, seconds);
                let city = get_str(&page.settings, "city", "南京栖霞");
                let data = self.weather.get(&city);
                if data.fetching() {
                    due = due.min(start + Duration::from_millis(500));
                }
                let mut visible = now.with_nanosecond(0).unwrap();
                if !seconds { visible = visible.with_second(0).unwrap(); }
                clock = Some((visible, self.clock_font.lock().unwrap().clone(), data));
                true
            }
            _ => false,
        };
        let key = stable.then(|| FrameKey {
            work,
            program: page.program.clone(),
            settings: page.settings.clone(),
            theme: theme.id.clone(),
            wallpaper: theme.wallpaper_path.as_ref().map(|p| (p.clone(), gallery::version(p.as_ref()))),
            system,
            focus,
            photo: photo.as_ref().map(|s| s.key),
            clock,
        });
        FramePlan { key, due, photo }
    }

    #[cfg(test)]
    fn frame_key(&self, page: &ProfilePage, theme: &ScreenTheme) -> Option<FrameKey> {
        self.prepare(page, theme, "", false).key
    }

    pub fn render_page(&self, page: &ProfilePage, theme: &ScreenTheme, stem: &str) -> Canvas2x {
        let plan = self.prepare(page, theme, stem, false);
        self.render_prepared(page, theme, &plan)
    }

    pub fn render_prepared(&self, page: &ProfilePage, theme: &ScreenTheme, plan: &FramePlan) -> Canvas2x {
        match page.program.as_str() {
            "clock_weather" => self.render_clock_weather(&page.settings, theme,
                plan.key.as_ref().unwrap().clock.as_ref().unwrap()),
            "system_monitor" => self.render_system_monitor(&page.settings, theme, plan.key.as_ref().unwrap().system.as_ref().unwrap()),
            "now_playing" => self.render_now_playing(&page.settings, theme),
            "focus_timer" => self.render_focus(plan.key.as_ref().unwrap().focus.unwrap(), &page.settings, theme),
            "countdown" => self.render_countdown(&page.settings, theme),
            "ticker" => self.render_ticker(&page.settings, theme),
            "custom_card" => self.render_custom_card(&page.settings, theme),
            "todos" | "ai_status" => self.render_work(page.program == "ai_status", plan.key.as_ref().unwrap().work.as_ref().unwrap(), theme),
            "gallery" => self.render_gallery(&page.settings, theme, plan.photo.as_ref().unwrap()),
            other => self.render_external(other, &page.id, &page.settings, theme),
        }
    }

    // ------------------------------------------------------------------ 1. Clock + Weather
    fn render_clock_weather(&self, s: &Map<String, Value>, theme: &ScreenTheme,
        (now, clock_style, weather): &ClockSnapshot) -> Canvas2x {
        let mut c = Canvas2x::new(Arc::clone(&self.fonts));
        c.fill_theme_bg(theme);

        let label = get_str(s, "label", "LUMASYNC HUB");
        let label = c.fonts.ellipsize(&label, 9.5, FontRole::Display, 235.);
        let city = get_str(s, "city", "南京栖霞");
        let show_sec = get_bool(s, "show_seconds", true);

        // Header
        c.draw_badge(14.0, 11.0, &label, theme.accent_primary, theme.badge_fg_dark);
        let wd = match now.weekday() {
            Weekday::Mon => "周一",
            Weekday::Tue => "周二",
            Weekday::Wed => "周三",
            Weekday::Thu => "周四",
            Weekday::Fri => "周五",
            Weekday::Sat => "周六",
            Weekday::Sun => "周日",
        };
        let date_str = format!("{}-{:02}-{:02}  {wd}", now.year(), now.month(), now.day());
        c.draw_text_right(414.0, 24.0, &date_str, 12.0, FontRole::Bold, theme.text_secondary);

        // Main time (left)
        let role = if clock_style == "mono" {
            FontRole::Mono
        } else {
            FontRole::Display
        };
        if clock_style == "flip" {
            // Split-flap mechanical clock tiles
            let hh = format!("{:02}", now.hour());
            let mm = format!("{:02}", now.minute());
            for (i, part) in [hh, mm].iter().enumerate() {
                let x = 16.0 + i as f32 * 102.0;
                c.fill_rounded_rect(x, 38.0, 90.0, 74.0, 10.0, theme.card_fill);
                c.stroke_rounded_rect(x, 38.0, 90.0, 74.0, 10.0, 1.0, theme.card_border);
                c.draw_text_center(x + 45.0, 98.0, part, 56.0, FontRole::Display, theme.text_primary);
                c.draw_line(x + 3.0, 75.0, x + 87.0, 75.0, 1.2, theme.bg_tl.with_alpha(180));
            }
            c.fill_circle(112.0, 65.0, 3.0, theme.accent_primary);
            c.fill_circle(112.0, 85.0, 3.0, theme.accent_primary);
            if show_sec {
                let ss = format!("{:02}", now.second());
                c.fill_rounded_rect(218.0, 64.0, 48.0, 48.0, 8.0, theme.card_fill);
                c.stroke_rounded_rect(218.0, 64.0, 48.0, 48.0, 8.0, 1.0, theme.card_border);
                c.draw_text_center(242.0, 99.0, &ss, 28.0, FontRole::Display, theme.accent_secondary);
                c.draw_line(221.0, 88.0, 263.0, 88.0, 1.0, theme.bg_tl.with_alpha(160));
            }
        } else {
            let hm = format!("{:02}:{:02}", now.hour(), now.minute());
            let font_sz = if show_sec { 68.0 } else { 76.0 };
            c.draw_text(16.0, 103.0, &hm, font_sz, role, theme.text_primary);
            if show_sec {
                let hm_w = c.fonts.measure(&hm, font_sz, role);
                let sec = format!(":{:02}", now.second());
                c.draw_text(16.0 + hm_w + 3.0, 103.0, &sec, 34.0, role, theme.accent_secondary);
            }
        }

        // Divider + weather card (right)
        c.draw_line(284.0, 40.0, 284.0, 120.0, 1.0, theme.divider);
        if let WeatherSnapshot::Current(wx) | WeatherSnapshot::Stale { data: wx, .. } = weather {
            c.draw_weather_icon(318.0, 68.0, 0.95, &wx.kind, theme.id == "warm");
            let temp = format!("{:.0}°", wx.temperature.round());
            c.draw_text(350.0, 80.0, &temp, 36.0, FontRole::Display, theme.text_primary);
            let desc = if matches!(weather, WeatherSnapshot::Stale { .. }) {
                format!("{} · {}", wx.desc, wx.city)
            } else { wx.desc.clone() };
            let desc = c.fonts.ellipsize(&desc, 13.0, FontRole::Bold, 118.0);
            c.draw_text(298.0, 103.0, &desc, 13.0, FontRole::Bold, theme.text_secondary);
            let detail = match weather {
                WeatherSnapshot::Stale { refreshing: true, .. } => "缓存数据 · 更新中".into(),
                WeatherSnapshot::Stale { .. } => "缓存数据 · 更新失败".into(),
                _ => match (wx.high, wx.low) {
                    (Some(hi), Some(lo)) => format!("{}  {:.0}°/{:.0}°", wx.city, hi.round(), lo.round()),
                    _ => wx.city.clone(),
                },
            };
            let detail_fit = c.fonts.ellipsize(&detail, 10.5, FontRole::Regular, 118.0);
            let detail_color = if matches!(weather, WeatherSnapshot::Stale { .. }) {
                theme.text_secondary
            } else { theme.text_muted };
            c.draw_text(298.0, 121.0, &detail_fit, 10.5, FontRole::Regular, detail_color);
        } else {
            c.draw_weather_icon(318.0, 68.0, 0.9, "cloud", theme.id == "warm");
            c.draw_text(352.0, 79.0, "--°", 32.0, FontRole::Display, theme.text_secondary);
            let city_fit = c.fonts.ellipsize(&city, 12.0, FontRole::Regular, 116.0);
            c.draw_text(298.0, 104.0, &city_fit, 12.0, FontRole::Regular, theme.text_secondary);
            let hint = match weather {
                WeatherSnapshot::Loading => "天气加载中…",
                WeatherSnapshot::MissingCity => "请设置天气城市",
                _ => "天气暂不可用 · 将重试",
            };
            let y = if city.trim().is_empty() { 104.0 } else { 121.0 };
            c.draw_text(298.0, y, hint, 10.0, FontRole::Regular, theme.text_secondary);
        }

        // Subtle footer left
        c.fill_circle(20.0, 127.0, 3.0, theme.accent_ok);
        c.draw_text(29.0, 130.5, "LIVE CLOCK  ·  428×140", 9.5, FontRole::Mono, theme.text_muted);
        c
    }

    // ------------------------------------------------------------------ 2. System Monitor
    fn render_system_monitor(&self, s: &Map<String, Value>, theme: &ScreenTheme,
                             (now, snap): &(NaiveDateTime, crate::telemetry::SystemSnapshot)) -> Canvas2x {
        let mut c = Canvas2x::new(Arc::clone(&self.fonts));
        c.fill_theme_bg(theme);
        let show_gpu = get_bool(s, "show_gpu", true);

        c.draw_badge(14.0, 11.0, "SYSTEM MONITOR", theme.accent_primary, theme.badge_fg_dark);
        let ts = now.format("%H:%M:%S").to_string();
        c.draw_text_right(414.0, 24.0, &ts, 11.0, FontRole::Mono, theme.text_secondary);

        let m = &snap.metrics;
        let percent = |value: Option<f64>| value.map_or_else(|| "--".into(), |v| format!("{v:.0}%"));
        let frequency = m.mhz.map_or_else(|| "--".into(), |mhz| format!("~{:.2} GHz", mhz / 1000.));
        let small = theme.text_secondary;
        c.fill_rounded_rect(14., 36., 152., if show_gpu { 44. } else { 94. }, 8., theme.card_fill);
        c.stroke_rounded_rect(14., 36., 152., if show_gpu { 44. } else { 94. }, 8., 0.8, theme.card_border);
        c.draw_text(23., 50., "CPU", 9.5, FontRole::Display, theme.accent_primary);
        if show_gpu {
            c.draw_text(23., 73., &percent(m.cpu), 24., FontRole::Display, theme.text_primary);
            c.draw_text_right(157., 70., &frequency, 10., FontRole::Mono, small);
            c.fill_rounded_rect(14., 86., 152., 44., 8., theme.card_fill);
            c.stroke_rounded_rect(14., 86., 152., 44., 8., 0.8, theme.card_border);
            c.draw_text(23., 100., "GPU", 9.5, FontRole::Display, theme.accent_secondary);
            let gpu = snap.gpu.as_ref();
            c.draw_text(23., 123., &percent(gpu.map(|g| g.util as f64)), 24., FontRole::Display, theme.accent_ok);
            if let Some(gpu) = gpu {
                let tc = if gpu.temp >= 75. { theme.accent_primary } else { theme.accent_secondary };
                c.draw_text_right(157., 104., &format!("{:.0}°C", gpu.temp), 12., FontRole::Display, tc);
                if gpu.mem_total_mb > 0. {
                    let vram = format!("{:.1}/{:.1} GiB", gpu.mem_used_mb / 1024., gpu.mem_total_mb / 1024.);
                    c.draw_text_right(157., 121., &vram, 9., FontRole::Mono, small);
                }
            }
        } else {
            c.draw_text(24., 102., &percent(m.cpu), 44., FontRole::Display, theme.text_primary);
            c.draw_text(26., 121., &frequency, 10.5, FontRole::Mono, small);
        }

        let rx = 178.;
        let rw = 236.;
        for (y, label, capacity, color, precision) in [
            (49., "内存", m.memory, theme.accent_secondary, 1),
            (84., "C 盘", m.disk, theme.accent_ok, 0),
        ] {
            let pct = capacity.map(|v| v.percent);
            c.draw_text(rx, y, label, 12., FontRole::Bold, theme.text_primary);
            c.draw_text(rx + 36., y, &percent(pct), 12., FontRole::Display, color);
            if let Some(v) = capacity {
                let text = format!("{:.*}/{:.*} GiB", precision, v.used, precision, v.total);
                c.draw_text_right(rx + rw, y, &text, 10.5, FontRole::Mono, small);
                c.draw_progress_bar(rx, y + 7., rw, 7., (v.percent / 100.) as f32, theme.track, color);
            }
        }

        for (x, arrow, speed, color) in [
            (rx, "↑", m.network.map(|n| n.up), Rgba::rgb(248, 114, 168)),
            (rx + 122., "↓", m.network.map(|n| n.down), theme.accent_secondary),
        ] {
            let rate = match speed {
                Some(v) if v >= 1. => format!("{v:.2} MiB/s"),
                Some(v) => format!("{:.1} KiB/s", v * 1024.),
                None => "--".into(),
            };
            c.fill_rounded_rect(x, 108., 114., 22., 6., theme.card_fill);
            c.draw_text(x + 8., 123., arrow, 11., FontRole::Bold, color);
            c.draw_text(x + 22., 123., &rate, 10.5, FontRole::Mono, small);
        }
        c
    }

    // ------------------------------------------------------------------ 3. Now Playing + Cover Art
    fn render_now_playing(&self, s: &Map<String, Value>, theme: &ScreenTheme) -> Canvas2x {
        let mut c = Canvas2x::new(Arc::clone(&self.fonts));
        c.fill_theme_bg(theme);
        let enable_lyrics = get_bool(s, "lyrics", true);
        let Some(media) = self.media.snapshot() else {
            c.draw_text_center(214.0, 77.0, "暂无媒体播放", 17.0, FontRole::Bold, theme.text_secondary);
            return c;
        };

        let progress = media.timeline.as_ref().map(|timeline| timeline.progress());
        let lyric = progress.filter(|_| enable_lyrics && !media.artist.is_empty())
            .and_then(|(elapsed, duration)| self.media.lyric_for(&media.title, &media.artist, duration, elapsed));
        Self::draw_track(&mut c, theme, &media, progress, lyric.as_deref());
        c
    }

    fn draw_track(
        c: &mut Canvas2x,
        theme: &ScreenTheme,
        media: &crate::telemetry::MediaSnapshot,
        progress: Option<(f64, f64)>,
        lyric: Option<&str>,
    ) {
        let playing = media.status == "Playing";
        // Album art with a font-independent fallback
        let art_x = 14.0;
        let art_y = 14.0;
        let art_s = 112.0;
        if let Some(ref cover) = media.cover {
            c.blit_rgba_cover(cover, art_x, art_y, art_s, art_s, 12.0);
            c.stroke_rounded_rect(art_x, art_y, art_s, art_s, 12.0, 1.0, theme.card_border);
        } else {
            c.fill_rounded_rect(art_x, art_y, art_s, art_s, 12.0, theme.card_fill);
            c.stroke_rounded_rect(art_x, art_y, art_s, art_s, 12.0, 1.0, theme.card_border);
            let ink = if playing { theme.accent_secondary } else { theme.text_secondary };
            c.fill_rounded_rect(58., 46., 34., 9., 2., ink);
            for x in [58., 87.] {
                c.fill_rect(x, 51., 5., 34., ink);
                c.fill_circle(x - 3., 85., 8., ink);
            }
        }

        let tx = 140.0;
        let tw = 274.0;
        let source = match media.status.as_str() {
            "Paused" => format!("已暂停 · {}", media.app_name),
            "Stopped" => format!("已停止 · {}", media.app_name),
            _ => media.app_name.clone(),
        };
        let source = c.fonts.ellipsize(&source, 10.0, FontRole::Regular, 108.0);
        let title_width = tw - c.fonts.measure(&source, 10.0, FontRole::Regular) - 10.0;
        let title = if media.title.is_empty() { "未知曲目" } else { &media.title };
        let title = c.fonts.ellipsize(title, 20.0, FontRole::Bold, title_width);
        let sub = [media.artist.as_str(), media.album.as_str()].into_iter()
            .filter(|t| !t.trim().is_empty() && *t != media.title)
            .collect::<Vec<_>>().join("  ·  ");
        let sub = c.fonts.ellipsize(&sub, 13.0, FontRole::Regular, tw);
        let y = match (progress, lyric) {
            (None, _) if sub.is_empty() => 77.0,
            (None, _) => 63.0,
            (_, None) => 48.0,
            _ => 35.0,
        };
        c.draw_text(tx, y, &title, 20.0, FontRole::Bold, theme.text_primary);
        c.draw_text_right(414.0, y - 3.0, &source, 10.0, FontRole::Regular, theme.text_secondary);
        c.draw_text(tx, y + 23.0, &sub, 13.0, FontRole::Regular, theme.text_secondary);
        if let Some(line) = lyric {
            let line = c.fonts.ellipsize(line, 14.0, FontRole::Bold, tw);
            c.draw_text(tx, 91.0, &line, 14.0, FontRole::Bold, theme.text_primary);
        }

        if let Some((elapsed, duration)) = progress {
            let time = |seconds: f64| {
                let n = seconds as u64;
                if n >= 3600 {
                    format!("{}:{:02}:{:02}", n / 3600, n / 60 % 60, n % 60)
                } else {
                    format!("{}:{:02}", n / 60, n % 60)
                }
            };
            let left = time(elapsed);
            let right = time(duration);
            let x = tx + c.fonts.measure(&left, 10.5, FontRole::Mono) + 8.0;
            let end = 414.0 - c.fonts.measure(&right, 10.5, FontRole::Mono) - 8.0;
            c.draw_text(tx, 122.0, &left, 10.5, FontRole::Mono, theme.text_secondary);
            c.draw_text_right(414.0, 122.0, &right, 10.5, FontRole::Mono, theme.text_secondary);
            c.draw_progress_bar(x, 116.0, end - x, 4.0, (elapsed / duration) as f32,
                theme.track, theme.accent_secondary);
        }
    }

    // ------------------------------------------------------------------ 4. Focus Timer
    fn render_focus(&self, (seconds, paused): (u64, bool), s: &Map<String, Value>, theme: &ScreenTheme) -> Canvas2x {
        let mut c = Canvas2x::new(Arc::clone(&self.fonts));
        c.fill_theme_bg(theme);
        let focus_sec = number("focus_timer", s, "focus_minutes") * 60.0;
        let break_sec = number("focus_timer", s, "break_minutes") * 60.0;
        let task = get_str(s, "task", "专注工作");

        // The ring, percentage and digits share one whole-second sample.
        let elapsed = seconds as f64;
        let cycle = (focus_sec + break_sec).max(1.0);
        let round = (elapsed / cycle).floor() as u32 + 1;
        let inside = elapsed % cycle;
        let is_focus = break_sec == 0.0 || inside < focus_sec;
        let total = if is_focus { focus_sec } else { break_sec };
        let remaining = if is_focus {
            (focus_sec - inside).max(0.0)
        } else {
            (cycle - inside).max(0.0)
        };
        let ratio = (1.0 - remaining / total).clamp(0.0, 1.0) as f32;

        let (badge, accent, hint) = if paused {
            ("PAUSED", theme.text_muted, "已暂停 · 点击继续")
        } else if is_focus {
            ("FOCUS MODE", theme.accent_primary, "保持专注，推进当下")
        } else {
            ("BREAK TIME", theme.accent_ok, "起身活动，放松眼睛")
        };

        c.draw_badge(14.0, 11.0, badge, accent, theme.badge_fg_dark);
        c.draw_text_right(
            414.0,
            24.0,
            &format!("ROUND {round:02}"),
            11.0,
            FontRole::Mono,
            theme.text_secondary,
        );

        let rem_i = remaining.round() as u64;
        let clock_str = format!("{:02}:{:02}", rem_i / 60, rem_i % 60);
        c.draw_text(
            18.0,
            96.0,
            &clock_str,
            66.0,
            FontRole::Display,
            if paused { theme.text_secondary } else { theme.text_primary },
        );
        c.draw_text(20.0, 122.0, hint, 11.5, FontRole::Regular, theme.text_muted);
        let task_fit = c.fonts.ellipsize(&format!("· {task}"), 13.0, FontRole::Bold, 175.0);
        c.draw_text(142.0, 122.0, &task_fit, 13.0, FontRole::Bold, theme.text_secondary);

        // Smooth 2× circular ring on right
        let cx = 358.0;
        let cy = 74.0;
        let r = 38.0;
        c.stroke_circle(cx, cy, r, 7.5, theme.track);
        c.draw_arc(cx, cy, r, -90.0, ratio * 360.0, 7.5, accent);
        let pct_str = format!("{:.0}%", ratio * 100.0);
        c.draw_text_center(cx, cy + 7.0, &pct_str, 18.0, FontRole::Display, theme.text_primary);
        c
    }

    // ------------------------------------------------------------------ 5. Countdown
    fn render_countdown(&self, s: &Map<String, Value>, theme: &ScreenTheme) -> Canvas2x {
        let mut c = Canvas2x::new(Arc::clone(&self.fonts));
        c.fill_theme_bg(theme);
        let title = get_str(s, "title", "跨年倒计时");
        let now = Local::now().naive_local();
        let target_str = get_str(s, "target", &next_new_year(now));
        let done_text = get_str(s, "done_text", "目标时刻已到达");
        let accent = parse_hex_color(&get_str(s, "accent", "#ff7a1a"), theme.accent_primary);

        c.draw_badge(14.0, 11.0, "COUNTDOWN", accent, theme.badge_fg_dark);
        let target_fit = c.fonts.ellipsize(&target_str, 10.5, FontRole::Mono, 260.);
        c.draw_text_right(414.0, 24.0, &target_fit, 10.5, FontRole::Mono, theme.text_muted);
        let t_fit = c.fonts.ellipsize(&title, 18.0, FontRole::Bold, 396.0);
        c.draw_text(16.0, 56.0, &t_fit, 18.0, FontRole::Bold, theme.text_primary);

        let target = NaiveDateTime::parse_from_str(&target_str, "%Y-%m-%d %H:%M")
            .or_else(|_| NaiveDateTime::parse_from_str(&target_str, "%Y-%m-%d %H:%M:%S"))
            .or_else(|_| {
                chrono::NaiveDate::parse_from_str(&target_str, "%Y-%m-%d")
                    .map(|d| d.and_hms_opt(0, 0, 0).unwrap())
            });

        if let Ok(tgt) = target {
            if tgt <= now {
                let done_text = c.fonts.ellipsize(&done_text, 28., FontRole::Bold, 396.);
                c.draw_text(16.0, 106.0, &done_text, 28.0, FontRole::Bold, theme.accent_ok);
            } else {
                let diff = (tgt.signed_duration_since(now).num_milliseconds() + 999).max(1000) / 1000;
                let d = diff / 86400;
                let h = (diff % 86400) / 3600;
                let m = (diff % 3600) / 60;
                let sec = diff % 60;
                let items = [(d, "天"), (h, "时"), (m, "分"), (sec, "秒")];
                for (i, (val, unit)) in items.iter().enumerate() {
                    let x = 16.0 + i as f32 * 101.0;
                    c.fill_rounded_rect(x, 68.0, 92.0, 58.0, 9.0, theme.card_fill);
                    c.stroke_rounded_rect(x, 68.0, 92.0, 58.0, 9.0, 0.8, theme.card_border);
                    c.draw_text_center(
                        x + 46.0,
                        105.0,
                        &format!("{val:02}"),
                        30.0,
                        FontRole::Display,
                        if i == 0 && accent.contrast(theme.card_fill) >= 3. { accent } else { theme.text_primary },
                    );
                    c.draw_text_center(x + 46.0, 121.0, unit, 10.0, FontRole::Regular, theme.text_muted);
                }
            }
        } else {
            c.draw_text(16.0, 102.0, "时间格式应为 YYYY-MM-DD HH:MM", 16.0, FontRole::Regular, theme.accent_danger);
        }
        c
    }

    // ------------------------------------------------------------------ 6. Ticker
    fn render_ticker(&self, s: &Map<String, Value>, theme: &ScreenTheme) -> Canvas2x {
        let mut c = Canvas2x::new(Arc::clone(&self.fonts));
        c.fill_theme_bg(theme);
        let text = get_str(s, "text", "LUMASYNC STUDIO v3").replace('\n', "   ·   ");
        let size = number("ticker", s, "size") as f32;
        let speed = number("ticker", s, "speed") as f32;
        let accent = parse_hex_color(&get_str(s, "accent", "#ff7a1a"), theme.accent_primary);

        let tw = c.fonts.measure(&text, size, FontRole::Bold);
        let span = tw + 460.0;
        let t = self.started_at.elapsed().as_secs_f32();
        let x = 428.0 - ((t * speed) % span);
        c.draw_line(0.0, 112.0, 428.0, 112.0, 1.0, theme.divider);
        c.fill_rounded_rect(x - 16.0, 56.0, 8.0, 26.0, 3.0, accent);
        c.draw_text(x, 82.0, &text, size, FontRole::Bold, theme.text_primary);
        c
    }

    // ------------------------------------------------------------------ 7. Custom Card
    fn render_work(&self, ai: bool, card: &crate::work::Card, theme: &ScreenTheme) -> Canvas2x {
        use crate::work::Kind;
        let mut c = Canvas2x::new(Arc::clone(&self.fonts));
        c.fill_theme_bg(theme);
        c.draw_badge(14., 10., if ai { "AI 工作台" } else { "待办清单" }, theme.accent_primary, theme.badge_fg_dark);
        c.draw_text_right(412., 24., &card.meta, 12., FontRole::Bold, theme.text_secondary);
        if card.rows.is_empty() {
            c.draw_text_center(214., 86., card.empty, 20., FontRole::Bold, theme.text_primary);
        }
        let single = card.rows.len() == 1;
        for (i, (title, label, kind)) in card.rows.iter().enumerate() {
            let color = match kind {
                Kind::Priority => Rgba::rgb(235, 129, 32),
                Kind::Active => theme.accent_secondary,
                Kind::Ended => theme.accent_ok,
                _ => theme.text_muted,
            };
            let y = if single { 79. } else { 56. + i as f32 * 32. };
            let size = if single { 22. } else { 16. };
            c.fill_circle(20., y - size * 0.35, 4., color);
            let width = if single || label.is_empty() { 376. } else if ai { 230. } else { 325. };
            let line = c.fonts.ellipsize(title, size, FontRole::Bold, width);
            c.draw_text(34., y, &line, size, FontRole::Bold, theme.text_primary);
            if single {
                c.draw_text(34., 110., label, 15., FontRole::Regular, theme.text_secondary);
            } else {
                c.draw_text_right(412., y, label, 13., FontRole::Regular, theme.text_secondary);
            }
        }
        c
    }

    fn render_custom_card(&self, s: &Map<String, Value>, theme: &ScreenTheme) -> Canvas2x {
        let mut c = Canvas2x::new(Arc::clone(&self.fonts));
        c.fill_theme_bg(theme);
        let badge = get_str(s, "badge", "STUDIO CARD");
        let title = get_str(s, "title", "保持专注，享受创造");
        let sub = get_str(s, "subtitle", "Lumasync Studio · 工业极简桌面副屏");
        let accent = parse_hex_color(&get_str(s, "accent", "#38d9ff"), theme.accent_secondary);

        c.fill_rect(0.0, 0.0, 5.0, 140.0, accent);
        let badge = c.fonts.ellipsize(&badge, 9.5, FontRole::Display, 374.);
        c.draw_badge(18.0, 14.0, &badge, accent, theme.badge_fg_dark);
        let t_fit = c.fonts.ellipsize(&title, 28.0, FontRole::Bold, 390.0);
        c.draw_text(18.0, 78.0, &t_fit, 28.0, FontRole::Bold, theme.text_primary);
        let sub_lines = c.fonts.wrap(&sub, 13.5, FontRole::Regular, 390.0, 2);
        let mut y = 106.0;
        for line in sub_lines {
            c.draw_text(18.0, y, &line, 13.5, FontRole::Regular, theme.text_secondary);
            y += 18.0;
        }
        c
    }

    // ------------------------------------------------------------------ 8. Gallery
    fn render_gallery(&self, s: &Map<String, Value>, theme: &ScreenTheme, sample: &gallery::Sample) -> Canvas2x {
        let img = match &sample.image {
            Ok(img) => img,
            Err(reason) => return render_error_card(Arc::clone(&self.fonts), theme,
                &get_str(s, "path", "demo_poster.png"), reason),
        };
        let mut c = Canvas2x::new(Arc::clone(&self.fonts));
        c.fill_theme_bg(theme);
        if get_str(s, "fit", "cover") == "contain" {
            c.blit_rgba_contain(img, 0.0, 0.0, 428.0, 140.0, 0.0);
        } else {
            c.blit_rgba_cover(img, 0.0, 0.0, 428.0, 140.0, 0.0);
        }
        c
    }

    // ------------------------------------------------------------------ External Plugin Bridge
    fn render_external(
        &self,
        type_id: &str,
        page_id: &str,
        settings: &Map<String, Value>,
        theme: &ScreenTheme,
    ) -> Canvas2x {
        let manifest = self
            .ext_manifests
            .lock()
            .ok()
            .and_then(|g| g.get(type_id).cloned());
        let Some(m) = manifest else {
            return render_error_card(
                Arc::clone(&self.fonts),
                theme,
                &format!("未找到内容程序：{type_id}"),
                "插件未加载",
            );
        };

        let mut should_spawn = false;
        let cached = {
            if let Ok(mut map) = self.ext_cache.lock() {
                if !map.contains_key(page_id) && map.len() >= 16 {
                    if let Some(old) = map.iter().filter(|(_, e)| !e.busy).min_by_key(|(_, e)| e.last_spawn)
                        .map(|(k, _)| k.clone()) {
                        map.remove(&old);
                    } else {
                        return render_error_card(self.fonts.clone(), theme, "请稍后重试", "插件忙");
                    }
                }
                let e = map.entry(page_id.to_string()).or_insert_with(|| ExtEntry {
                    last_spawn: Instant::now() - Duration::from_secs(60),
                    busy: false,
                    result: None,
                });
                if !e.busy && e.last_spawn.elapsed().as_secs_f64() >= m.refresh_interval.max(0.5) {
                    e.busy = true;
                    e.last_spawn = Instant::now();
                    should_spawn = true;
                }
                match &e.result {
                    Some(ExtResult::Png(img)) => Some(ExtResult::Png(img.clone())),
                    Some(ExtResult::Card { badge, title, body, accent }) => Some(ExtResult::Card {
                        badge: badge.clone(),
                        title: title.clone(),
                        body: body.clone(),
                        accent: accent.clone(),
                    }),
                    Some(ExtResult::Error(s)) => Some(ExtResult::Error(s.clone())),
                    None => None,
                }
            } else {
                None
            }
        };

        if should_spawn {
            let ext_cache = Arc::clone(&self.ext_cache);
            let pid = page_id.to_string();
            let settings_json = serde_json::to_string(settings).unwrap_or_else(|_| "{}".into());
            std::thread::Builder::new()
                .name("lumasync-ext-plugin".into())
                .spawn(move || {
                    let res = run_external_command(&m.command, &m.output, &settings_json);
                    if let Ok(mut map) = ext_cache.lock() {
                        if let Some(e) = map.get_mut(&pid) {
                            e.busy = false;
                            e.result = Some(res);
                        }
                    }
                })
                .ok();
        }

        match cached {
            Some(ExtResult::Png(img)) => {
                let mut c = Canvas2x::new(Arc::clone(&self.fonts));
                c.fill_theme_bg(theme);
                c.blit_rgba_cover(&img, 0.0, 0.0, 428.0, 140.0, 0.0);
                c
            }
            Some(ExtResult::Card { badge, title, body, accent }) => {
                render_notification_card(Arc::clone(&self.fonts), theme, &title, &body, &badge, &accent)
            }
            Some(ExtResult::Error(err)) => {
                render_error_card(Arc::clone(&self.fonts), theme, &err, &m.name)
            }
            None => render_notification_card(
                Arc::clone(&self.fonts),
                theme,
                &m.name,
                "外部插件首次加载中…",
                "PLUGIN",
                "#38d9ff",
            ),
        }
    }
}

fn run_external_command(cmd_line: &str, output_mode: &str, stdin_json: &str) -> ExtResult {
    let mut parts = cmd_line.split_whitespace();
    let Some(program) = parts.next() else {
        return ExtResult::Error("命令为空".into());
    };
    let args: Vec<&str> = parts.collect();
    let mut child = match Command::new(program)
        .args(args)
        .current_dir(app_root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return ExtResult::Error(format!("启动失败: {e}")),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(stdin_json.as_bytes());
    }
    let out = match child.wait_with_output() {
        Ok(o) => o,
        Err(e) => return ExtResult::Error(format!("等待输出失败: {e}")),
    };
    if !out.status.success() {
        return ExtResult::Error(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    if output_mode.eq_ignore_ascii_case("png") {
        match image::load_from_memory(&out.stdout) {
            Ok(img) => ExtResult::Png(img.to_rgba8()),
            Err(e) => ExtResult::Error(format!("PNG 解析失败: {e}")),
        }
    } else {
        match serde_json::from_slice::<Value>(&out.stdout) {
            Ok(v) => ExtResult::Card {
                badge: v.get("badge").and_then(|x| x.as_str()).unwrap_or("PLUGIN").into(),
                title: v.get("title").and_then(|x| x.as_str()).unwrap_or("外部插件").into(),
                body: v.get("body").and_then(|x| x.as_str()).unwrap_or("").into(),
                accent: v.get("accent").and_then(|x| x.as_str()).unwrap_or("#38d9ff").into(),
            },
            Err(e) => ExtResult::Error(format!("JSON 解析失败: {e}")),
        }
    }
}

fn get_str(s: &Map<String, Value>, key: &str, default: &str) -> String {
    s.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or(default)
        .to_string()
}

fn get_bool(s: &Map<String, Value>, key: &str, default: bool) -> bool {
    s.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires live Windows counters, physical network and NVIDIA GPU"]
    fn live_monitor_frame() {
        let ctx = RenderContext::new("sans".into());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let snap = ctx.system.snapshot(true);
            let m = &snap.metrics;
            if m.cpu.is_some() && m.mhz.is_some() && m.memory.is_some() && m.disk.is_some()
                && m.network.is_some() && snap.gpu.is_some() {
                println!("{snap:?}");
                let frame = ctx.render_system_monitor(&Map::new(), &ScreenTheme::from_id("warm", ""),
                    &(Local::now().naive_local(), snap));
                if let Ok(dir) = std::env::var("STUDIO_SCREENSHOTS") {
                    std::fs::write(std::path::Path::new(&dir).join("monitor-live.png"), frame.to_png_bytes()).unwrap();
                }
                break;
            }
            assert!(Instant::now() < deadline, "incomplete sample: {snap:?}");
            std::thread::sleep(Duration::from_millis(350));
        }
    }

    #[test]
    fn monitor_missing_and_full_load_frames() {
        use crate::telemetry::{SystemSnapshot, GpuSnapshot};
        use crate::system_metrics::{Metrics, Capacity, Rates};
        let ctx = RenderContext::new("sans".into());
        let now = Local::now().naive_local();
        let theme = ScreenTheme::from_id("warm", "");
        let render = |snap| ctx.render_system_monitor(&Map::new(), &theme, &(now, snap));
        let empty = render(SystemSnapshot::default());
        let full = render(SystemSnapshot {
            metrics: Metrics {
                cpu: Some(100.), mhz: Some(5180.),
                memory: Some(Capacity { used: 13.2, total: 15.2, percent: 87. }),
                disk: Some(Capacity { used: 797., total: 954., percent: 84. }),
                network: Some(Rates { up: 0.1, down: 10. }),
            },
            gpu: Some(GpuSnapshot { util: 100., temp: 72., mem_used_mb: 12800., mem_total_mb: 16311., ..Default::default() }),
        });
        assert!(empty.pixmap.data() != full.pixmap.data());
        if let Ok(dir) = std::env::var("STUDIO_SCREENSHOTS") {
            let dir = std::path::Path::new(&dir);
            std::fs::write(dir.join("monitor-empty.png"), empty.to_png_bytes()).unwrap();
            std::fs::write(dir.join("monitor-full.png"), full.to_png_bytes()).unwrap();
        }
    }

    #[test]
    #[ignore = "requires an active Windows media session"]
    fn live_media_card() {
        let ctx = RenderContext::new("sans".into());
        let media = (0..50).find_map(|_| {
            let snap = ctx.media.snapshot();
            if snap.is_none() { std::thread::sleep(Duration::from_millis(100)); }
            snap
        }).expect("no active media session");
        println!("source={} state={} timeline={} cover={:?}", media.app_name, media.status,
            media.timeline.is_some(), media.cover.as_ref().map(|img| img.dimensions()));
        let mut settings = Map::new();
        settings.insert("lyrics".into(), Value::Bool(false));
        let card = ctx.render_now_playing(&settings, &ScreenTheme::from_id("warm", ""));
        assert_eq!(card.to_rgb888().len(), 428 * 140 * 3);
    }

    #[test]
    fn music_card_handles_missing_progress_and_lyrics() {
        let fonts = FontBank::load();
        let theme = ScreenTheme::from_id("warm", "");
        let media = crate::telemetry::MediaSnapshot {
            app_name: "网易云音乐".into(), title: "远方".into(), artist: "示例歌手".into(),
            album: String::new(), status: "Playing".into(), timeline: None, cover: None,
        };
        let draw = |name: &str, progress, lyric: Option<&str>| {
            let mut card = Canvas2x::new(fonts.clone());
            card.fill_theme_bg(&theme);
            RenderContext::draw_track(&mut card, &theme, &media, progress, lyric);
            if let Ok(dir) = std::env::var("STUDIO_SCREENSHOTS") {
                std::fs::write(std::path::Path::new(&dir).join(name), card.to_png_bytes()).unwrap();
            }
            card
        };
        let idle = draw("no-time.png", None, None);
        let timed = draw("progress.png", Some((84., 272.)), None);
        let line = draw("lyric.png", Some((84., 272.)), Some("同步歌词示例"));
        assert!(idle.pixmap.data() != timed.pixmap.data());
        assert!(timed.pixmap.data() != line.pixmap.data());
    }

    #[test]
    fn cached_background_matches_original_pixels() {
        let fonts = FontBank::load();
        for id in ["warm", "warm", "industrial", "industrial", "warm"] {
            let t = ScreenTheme::from_id(id, "");
            let mut original = Canvas2x::new(fonts.clone());
            original.fill_linear_gradient(t.bg_tl, t.bg_br);
            original.fill_circle(408.0, 134.0, 135.0, t.bg_glow);
            let mut cached = Canvas2x::new(fonts.clone());
            cached.fill_theme_bg(&t);
            assert!(original.pixmap.data() == cached.pixmap.data());
        }
    }

    #[test]
    fn cached_wallpaper_and_scrim_match_uncached_drawing() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../demo_poster.png");
        let t = ScreenTheme::from_id("wallpaper", path.to_str().unwrap());
        let fonts = FontBank::load();
        let mut original = Canvas2x::new(fonts.clone());
        original.fill_linear_gradient(t.bg_tl, t.bg_br);
        original.fill_circle(408.0, 134.0, 135.0, t.bg_glow);
        original.blit_rgba_cover(&image::open(path).unwrap().into_rgba8(), 0., 0., 428., 140., 0.);
        original.fill_rect(0., 0., 428., 140., Rgba(8, 10, 16, t.wallpaper_scrim));
        for _ in 0..2 {
            let mut actual = Canvas2x::new(fonts.clone());
            actual.fill_theme_bg(&t);
            assert!(actual.pixmap.data() == original.pixmap.data());
        }
    }

    #[test]
    fn repeated_card_can_skip_only_identical_inputs() {
        let ctx = RenderContext::new("sans".into());
        let t = ScreenTheme::from_id("warm", "");
        let mut page = ProfilePage {
            id: "test".into(), name: "test".into(), enabled: true,
            program: "custom_card".into(), duration: 8.0, settings: Map::new(),
        };
        let key = ctx.frame_key(&page, &t);
        assert!(key.is_some());
        let start = Instant::now();
        for _ in 0..100 {
            std::hint::black_box(ctx.render_page(&page, &t, "").to_rgb888());
        }
        let redraw = start.elapsed();
        let start = Instant::now();
        for _ in 0..100 {
            assert!(ctx.frame_key(&page, &t) == key);
        }
        println!("100 static frames: redraw={redraw:?}, compare={:?}", start.elapsed());
        assert!(ctx.frame_key(&page, &ScreenTheme::from_id("industrial", "")) != key);
        page.settings.insert("title".into(), Value::String("edited".into()));
        assert!(ctx.frame_key(&page, &t) != key);
        page.program = "gallery".into();
        let image = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../demo_poster.png");
        page.settings.insert("path".into(), Value::String(image.display().to_string()));
        let first = ctx.prepare(&page, &t, "", false);
        assert!(first.photo.as_ref().unwrap().image.is_ok());
        assert!(first.key.is_some() && first.key == ctx.prepare(&page, &t, "", false).key);
        assert!(first.due.saturating_duration_since(Instant::now()) > Duration::from_secs(1));
        for program in ["ticker", "countdown"] {
            page.program = program.into();
            assert!(ctx.frame_key(&page, &t).is_none());
        }
    }

    #[test]
    fn timer_preview_is_read_only_and_profiles_are_independent() {
        let ctx = RenderContext::new("sans".into());
        let theme = ScreenTheme::from_id("warm", "");
        let mut pg = ProfilePage { program: "focus_timer".into(), ..ProfilePage::default() };
        let snapshot = |page: &ProfilePage, stem: &str, playing| {
            ctx.prepare(page, &theme, stem, playing).key.unwrap().focus.unwrap()
        };
        let _thumbnail = ctx.render_page(&pg, &theme, "one");
        assert_eq!(snapshot(&pg, "one", false), (0, false));
        pg.enabled = false;
        let _ = snapshot(&pg, "one", true);
        assert!(ctx.focus_map.lock().unwrap().is_empty());
        pg.enabled = true;
        assert_eq!(snapshot(&pg, "one", true), (0, false));
        assert_eq!(ctx.focus_map.lock().unwrap().len(), 1);
        ctx.focus_action("one", &pg, "pause");
        ctx.focus_action("one", &pg, "skip");
        assert_eq!(snapshot(&pg, "one", false), (1500, true));
        assert_eq!(snapshot(&pg, "copy", true), (0, false));
        ctx.move_timers("one", Some("renamed"));
        assert_eq!(snapshot(&pg, "renamed", false), (1500, true));
        assert_eq!(snapshot(&pg, "one", false), (0, false));
        ctx.move_timers("renamed", None);
        assert_eq!(snapshot(&pg, "renamed", false), (0, false));
    }

    #[test]
    fn focus_ring_only_changes_at_second_boundaries() {
        let ctx = RenderContext::new("sans".into());
        let theme = ScreenTheme::from_id("warm", "");
        let pg = ProfilePage { id: "timer".into(), program: "focus_timer".into(),
            name: "timer".into(), duration: 8., enabled: true, settings: Map::new() };
        ctx.focus_action("", &pg, "pause");
        let frame = |elapsed| {
            ctx.focus_map.lock().unwrap().get_mut("").unwrap().get_mut(&pg.id).unwrap().paused_elapsed = elapsed;
            ctx.render_page(&pg, &theme, "").to_rgb888()
        };
        let a = frame(321.01);
        assert!(a == frame(321.99));
        assert!(a != frame(322.0));
        ctx.focus_action("", &pg, "resume");
        let plan = ctx.prepare(&pg, &theme, "", false);
        let at = ctx.focus_map.lock().unwrap()[""][&pg.id].started_at;
        assert_eq!(plan.due, at + Duration::from_secs(1));
        ctx.focus_action("", &pg, "reset");
        assert_eq!(ctx.frame_key(&pg, &theme).unwrap().focus, Some((0, false)));
        ctx.focus_action("", &pg, "skip");
        assert_eq!(ctx.frame_key(&pg, &theme).unwrap().focus, Some((1500, false)));
    }

    #[test]
    fn weather_and_custom_color_frames_match_their_visible_state() {
        use crate::telemetry::WeatherData;
        let ctx = RenderContext::new("sans".into());
        let theme = ScreenTheme::from_id("warm", "");
        let data = WeatherData { city: "南京栖霞".into(), temperature: -12., high: Some(0.),
            low: Some(-15.), code: 71, desc: "小雪".into(), kind: "snow".into() };
        let when = NaiveDateTime::parse_from_str("2027-01-01 20:16", "%Y-%m-%d %H:%M").unwrap();
        let save = |name: &str, canvas: &Canvas2x| {
            if let Some(dir) = std::env::var_os("STUDIO_SCREENSHOTS") {
                std::fs::write(std::path::Path::new(&dir).join(format!("{name}.png")), canvas.to_png_1x()).unwrap();
            }
        };
        let mut frames = std::collections::HashSet::new();
        for (name, weather) in [
            ("loading", WeatherSnapshot::Loading),
            ("no-city", WeatherSnapshot::MissingCity),
            ("offline", WeatherSnapshot::Unavailable),
            ("current", WeatherSnapshot::Current(data.clone())),
            ("refreshing", WeatherSnapshot::Stale { data: data.clone(), refreshing: true }),
            ("stale", WeatherSnapshot::Stale { data, refreshing: false }),
        ] {
            let mut fields = Map::new();
            if name == "no-city" { fields.insert("city".into(), "".into()); }
            let canvas = ctx.render_clock_weather(&fields, &theme, &(when, "sans".into(), weather));
            save(name, &canvas);
            assert!(frames.insert(canvas.to_rgb888()));
        }
        let mut fields = Map::new();
        fields.insert("accent".into(), "#ffffff".into());
        fields.insert("badge".into(), "明亮徽章 · 暖灰纸感".into());
        save("custom-white", &ctx.render_custom_card(&fields, &theme));
        fields.insert("accent".into(), "#ffee00".into());
        save("countdown-bright", &ctx.render_countdown(&fields, &theme));
    }

    #[test]
    fn new_year_default_advances_only_across_the_year_boundary() {
        for (now, expected) in [("2026-12-31 23:59", "2027-01-01 00:00"),
                               ("2027-01-01 00:00", "2028-01-01 00:00")] {
            let t = NaiveDateTime::parse_from_str(now, "%Y-%m-%d %H:%M").unwrap();
            assert_eq!(next_new_year(t), expected);
        }
    }

    #[test]
    fn clock_wakes_at_visible_boundaries() {
        let now = chrono::NaiveDate::from_ymd_opt(2026,12,31).unwrap()
            .and_hms_milli_opt(23,59,57,892).unwrap();
        assert_eq!(next_tick(now, true), Duration::from_millis(108));
        assert_eq!(next_tick(now, false), Duration::from_millis(2108));
        assert_eq!(next_tick(now.with_second(0).unwrap().with_nanosecond(0).unwrap(), false), Duration::from_secs(60));
    }

    #[test]
    fn work_cards_render_populated_and_update_keys() {
        let ctx = RenderContext::new("sans".into());
        let theme = ScreenTheme::from_id("warm", "");
        let mut page = ProfilePage { program: "todos".into(), ..Default::default() };
        *ctx.work.todos.lock().unwrap() = Ok(Vec::new());
        let empty = ctx.frame_key(&page, &theme);
        *ctx.work.todos.lock().unwrap() = Ok(serde_json::from_value(serde_json::json!([
            {"id":"a","title":"整理实验数据","done":false,"pinned":false},
            {"id":"b","title":"完成论文第三章","done":false,"pinned":true},
            {"id":"c","title":"检查小屏在长标题和不同主题下的显示效果，核对文字是否正确截断","done":false,"pinned":false},
            {"id":"d","title":"更新软件","done":true,"pinned":false}
        ])).unwrap());
        assert!(empty != ctx.frame_key(&page, &theme));
        use crate::work::Provider::*;
        for (provider, payload) in [
            (Codex, serde_json::json!({"session_id":"one","turn_id":"1","hook_event_name":"UserPromptSubmit","cwd":"灵驹"})),
            (Gemini, serde_json::json!({"session_id":"two","hook_event_name":"Notification","notification_type":"ToolPermission","cwd":"实验数据"})),
            (Antigravity, serde_json::json!({"conversationId":"three","hookEventName":"Stop","cwd":"文献整理"}))
        ] {
            let bytes = serde_json::to_vec(&payload).unwrap();
            ctx.work.ai.lock().unwrap().receive(crate::work::parse(provider, &bytes).unwrap(), Instant::now());
        }
        for program in ["todos", "ai_status"] {
            page.program = program.into();
            let plan = ctx.prepare(&page, &theme, "", false);
            assert_eq!(plan.key.as_ref().unwrap().work.as_ref().unwrap().rows.len(), 3);
            assert!(plan.key == ctx.frame_key(&page, &theme));
            let c = ctx.render_prepared(&page, &theme, &plan);
            let rgb = c.to_rgb888();
            let mut wire = vec![0; crate::protocol::RGB565_BYTES];
            c.write_rgb565(&mut wire);
            assert!(wire == crate::protocol::encode_rgb_to_rgb565(&rgb));
            if let Some(dir) = std::env::var_os("STUDIO_SCREENSHOTS") {
                image::RgbImage::from_raw(428, 140, rgb).unwrap()
                    .save(std::path::Path::new(&dir).join(format!("{program}.png"))).unwrap();
            }
        }
    }

    #[test]
    fn showcase_matches_the_catalog_and_has_its_own_page_ids() {
        use crate::settings::Profile;
        let demo: Profile = serde_json::from_str(include_str!("../../profiles/showcase.json")).unwrap();
        let default: Profile = serde_json::from_str(include_str!("../../profiles/default.json")).unwrap();
        let mut ids: std::collections::HashSet<_> = default.pages.iter().map(|p| &p.id).collect();
        let mut programs = std::collections::HashSet::new();
        for page in &demo.pages {
            assert!(page.enabled && ids.insert(&page.id) && programs.insert(&page.program));
            let schema = builtin_schema(&page.program).unwrap();
            for k in page.settings.keys() {
                assert!(schema.fields.iter().any(|f| f.key == *k), "{}: unknown {k}", page.program);
            }
            if page.program == "countdown" { assert!(!page.settings.contains_key("target")); }
        }
        assert_eq!(programs.len(), builtin_schemas().len());
    }

    #[test]
    fn all_builtin_programs_render_cleanly() {
        let ctx = RenderContext::new("sans".into());
        let theme = ScreenTheme::from_id("industrial", "");
        for schema in builtin_schemas() {
            let mut settings = Map::new();
            for f in &schema.fields {
                settings.insert(f.key.clone(), f.default.clone());
            }
            let page = ProfilePage {
                id: format!("t_{}", schema.type_id),
                name: schema.name.clone(),
                program: schema.type_id.clone(),
                duration: 8.0,
                enabled: true,
                settings,
            };
            let canvas = ctx.render_page(&page, &theme, "");
            let rgb = canvas.to_rgb888();
            assert_eq!(rgb.len(), 428 * 140 * 3, "{}", schema.type_id);
            let mut wire = vec![0; crate::protocol::RGB565_BYTES];
            canvas.write_rgb565(&mut wire);
            assert!(wire == crate::protocol::encode_rgb_to_rgb565(&rgb), "{}", schema.type_id);
        }
    }
}
