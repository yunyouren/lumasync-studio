//! Background telemetry services: System (CPU/GPU/RAM/Disk/Net), native WinRT SMTC
//! (with album art thumbnail), LRCLIB synced lyrics, and Open-Meteo weather.

use crate::settings::cache_dir;
use image::RgbaImage;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use crate::system_metrics::{Metrics, Sampler};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// ---------------------------------------------------------------------------
// System telemetry (Windows counters + optional NVML with a compatibility fallback)
// ---------------------------------------------------------------------------

#[allow(dead_code)]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpuSnapshot {
    pub source: &'static str,
    pub name: String,
    pub util: f32,
    pub temp: f32,
    pub mem_used_mb: f32,
    pub mem_total_mb: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SystemSnapshot {
    pub metrics: Metrics,
    pub gpu: Option<GpuSnapshot>,
}

pub struct SystemTelemetry {
    demand: std::sync::mpsc::SyncSender<bool>,
    data: Arc<Mutex<Option<(Instant, SystemSnapshot)>>>,
}

fn poll_nvidia_smi() -> Option<GpuSnapshot> {
    let smi = std::env::var_os("SystemRoot").map(std::path::PathBuf::from)?
        .join("System32").join("nvidia-smi.exe");
    let out = Command::new(if smi.is_file() { smi } else {
        std::path::PathBuf::from(std::env::var_os("ProgramFiles")?).join(r"NVIDIA Corporation\NVSMI\nvidia-smi.exe")
    })
        .args([
            "--query-gpu=name,utilization.gpu,temperature.gpu,memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next()?.trim();
    let parts: Vec<&str> = line.split(',').map(str::trim).collect();
    if parts.len() < 5 {
        return None;
    }
    Some(GpuSnapshot {
        name: parts[0].to_string(),
        source: "nvidia-smi",
        util: parts[1].parse().ok()?,
        temp: parts[2].parse().ok()?,
        mem_used_mb: parts[3].parse().ok()?,
        mem_total_mb: parts[4].parse().ok()?,
    })
}

impl SystemTelemetry {
    pub fn start() -> Arc<Self> {
        let data = Arc::new(Mutex::new(None));
        let data_bg = Arc::clone(&data);
        // Coalesce preview and broadcast requests. Sleep indefinitely between active pages.
        let (demand, requests) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("lumasync-sys".into())
            .spawn(move || {
                let mut sampler = None;
                let mut last_gpu_at = Instant::now() - Duration::from_secs(10);
                let mut gpu_cache: Option<GpuSnapshot> = None;
                let mut gpu_failures = 0u32;
                let mut driver = None;
                let mut retry_nvml = last_gpu_at;
                loop {
                    // Release the driver on long inactive periods (also lets a laptop GPU sleep).
                    let gpu_requested: bool = if driver.is_some() {
                        match requests.recv_timeout(Duration::from_secs(5)) {
                            Ok(want) => want,
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                                driver = None;
                                continue;
                            }
                            Err(_) => break,
                        }
                    } else {
                        let Ok(want) = requests.recv() else { break };
                        want
                    };
                    if !gpu_requested {
                        driver = None;
                        if last_gpu_at.elapsed() >= Duration::from_secs(5) { gpu_cache = None; }
                    }
                    let sampler = sampler.get_or_insert_with(Sampler::new);
                    let sampled = Instant::now();
                    let metrics = sampler.sample();
                    let interval = if gpu_failures >= 3 { 60 } else { 2 };
                    if gpu_requested && last_gpu_at.elapsed() >= Duration::from_secs(interval) {
                        last_gpu_at = Instant::now();
                        if driver.is_none() && last_gpu_at >= retry_nvml {
                            driver = crate::nvml::Nvml::open();
                        }
                        gpu_cache = driver.as_ref().and_then(crate::nvml::Nvml::read);
                        if gpu_cache.is_none() {
                            driver = None;
                            retry_nvml = last_gpu_at + Duration::from_secs(60);
                            gpu_cache = poll_nvidia_smi();
                        }
                        gpu_failures = if gpu_cache.is_some() { 0 } else { gpu_failures.saturating_add(1) };
                    }

                    if let Ok(mut snap) = data_bg.lock() {
                        *snap = Some((sampled, SystemSnapshot { metrics, gpu: gpu_cache.clone() }));
                    }
                    std::thread::sleep(Duration::from_millis(600));
                }
            })
            .ok();
        Arc::new(Self { demand, data })
    }

    pub fn request_sample(&self, gpu: bool) {
        let _ = self.demand.try_send(gpu);
    }

    pub fn gpu_source(&self) -> Option<&'static str> {
        self.data.lock().ok()?.as_ref()?.1.gpu.as_ref().map(|g| g.source)
    }

    pub fn snapshot(&self, gpu: bool) -> SystemSnapshot {
        self.request_sample(gpu);
        self.data.lock().ok().and_then(|g| {
            g.as_ref().filter(|(at, _)| at.elapsed() < Duration::from_secs(5))
                .map(|(_, snap)| snap.clone())
        }).unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// Weather telemetry (Open-Meteo + disk cache)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WeatherData {
    pub city: String,
    pub temperature: f64,
    pub high: Option<f64>,
    pub low: Option<f64>,
    pub code: i64,
    pub desc: String,
    pub kind: String,
}

fn wmo_info(code: i64) -> (&'static str, &'static str) {
    match code {
        0 => ("晴", "sun"),
        1 => ("大致晴朗", "sun"),
        2 => ("多云", "partly"),
        3 => ("阴", "cloud"),
        45 | 48 => ("雾", "fog"),
        51..=67 | 80..=82 => ("雨", "rain"),
        71..=77 | 85..=86 => ("雪", "snow"),
        95..=99 => ("雷暴", "thunder"),
        _ => ("多云", "cloud"),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedWeather {
    saved_at: u64,
    data: WeatherData,
}

fn weather_cache_path(city: &str) -> std::path::PathBuf {
    let mut sha = sha1_smol::Sha1::new();
    sha.update(city.as_bytes());
    let hex = sha.digest().to_string();
    cache_dir().join(format!("weather_{}.json", &hex[..10]))
}

fn fetch_weather_http(city: &str) -> Result<WeatherData, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(7))
        .user_agent(concat!("LumasyncStudio/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;

    let mut candidates = vec![city.trim().to_string()];
    if let Some(first) = city.split_whitespace().next() {
        if first != city.trim() {
            candidates.push(first.to_string());
        }
    }
    if city.chars().count() >= 4 && !city.is_ascii() {
        candidates.push(city.chars().take(2).collect());
    }

    let mut coords: Option<(f64, f64)> = None;
    for cand in candidates {
        let resp = client
            .get("https://geocoding-api.open-meteo.com/v1/search")
            .query(&[("name", cand.as_str()), ("count", "1"), ("language", "zh"), ("format", "json")])
            .send();
        if let Ok(r) = resp {
            if let Ok(v) = r.json::<serde_json::Value>() {
                if let Some(item) = v.get("results").and_then(|x| x.as_array()).and_then(|a| a.first()) {
                    if let (Some(lat), Some(lon)) = (
                        item.get("latitude").and_then(|x| x.as_f64()),
                        item.get("longitude").and_then(|x| x.as_f64()),
                    ) {
                        coords = Some((lat, lon));
                        break;
                    }
                }
            }
        }
    }
    let (lat, lon) = coords.ok_or_else(|| format!("找不到城市：{city}"))?;

    let forecast: serde_json::Value = client
        .get("https://api.open-meteo.com/v1/forecast")
        .query(&[
            ("latitude", lat.to_string()),
            ("longitude", lon.to_string()),
            ("current", "temperature_2m,weather_code".into()),
            ("daily", "temperature_2m_max,temperature_2m_min".into()),
            ("timezone", "auto".into()),
            ("forecast_days", "1".into()),
        ])
        .send()
        .map_err(|e| e.to_string())?
        .json()
        .map_err(|e| e.to_string())?;

    let temp = forecast
        .pointer("/current/temperature_2m")
        .and_then(|x| x.as_f64())
        .ok_or_else(|| "缺少温度数据".to_string())?;
    let code = forecast
        .pointer("/current/weather_code")
        .and_then(|x| x.as_i64())
        .unwrap_or(3);
    let high = forecast
        .pointer("/daily/temperature_2m_max/0")
        .and_then(|x| x.as_f64());
    let low = forecast
        .pointer("/daily/temperature_2m_min/0")
        .and_then(|x| x.as_f64());
    let (desc, kind) = wmo_info(code);
    Ok(WeatherData {
        city: city.trim().to_string(),
        temperature: temp,
        high,
        low,
        code,
        desc: desc.into(),
        kind: kind.into(),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub enum WeatherSnapshot {
    MissingCity,
    Loading,
    Unavailable,
    Current(WeatherData),
    Stale { data: WeatherData, refreshing: bool },
}

impl WeatherSnapshot {
    pub fn fetching(&self) -> bool {
        matches!(self, Self::Loading | Self::Stale { refreshing: true, .. })
    }
}

struct WeatherEntry {
    data: Option<WeatherData>,
    last_attempt: Option<Instant>,
    last_success: u64,
    busy: bool,
}

impl WeatherEntry {
    fn stale(&self, now: u64) -> bool {
        self.data.is_none() || now.saturating_sub(self.last_success) >= 900
    }

    fn snapshot(&self, now: u64) -> WeatherSnapshot {
        match self.data.clone() {
            None if self.busy => WeatherSnapshot::Loading,
            None => WeatherSnapshot::Unavailable,
            Some(data) if self.stale(now) => WeatherSnapshot::Stale { data, refreshing: self.busy },
            Some(data) => WeatherSnapshot::Current(data),
        }
    }
}

pub struct WeatherTelemetry {
    entries: Arc<Mutex<HashMap<String, WeatherEntry>>>,
}

impl WeatherTelemetry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn get(&self, city: &str) -> WeatherSnapshot {
        if city.trim().is_empty() { return WeatherSnapshot::MissingCity; }
        self.lookup(city.trim().to_string()).unwrap_or(WeatherSnapshot::Unavailable)
    }

    fn lookup(&self, key: String) -> Option<WeatherSnapshot> {
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let mut should_fetch = false;
        let result = {
            let mut map = self.entries.lock().ok()?;
            if !map.contains_key(&key) && map.len() >= 32 {
                let oldest = map.iter().filter(|(_, v)| !v.busy)
                    .min_by_key(|(_, v)| v.last_attempt).map(|(k, _)| k.clone())?;
                map.remove(&oldest);
            }
            let entry = map.entry(key.clone()).or_insert_with(|| {
                let path = weather_cache_path(&key);
                let cached = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|s| serde_json::from_str::<CachedWeather>(&s).ok());
                WeatherEntry {
                    data: cached.as_ref().map(|c| c.data.clone()),
                    last_attempt: None,
                    last_success: cached.map(|c| c.saved_at).unwrap_or(0),
                    busy: false,
                }
            });
            let cooled = entry.last_attempt.is_none_or(|t| t.elapsed() >= Duration::from_secs(45));
            if !entry.busy && entry.stale(now_unix) && cooled {
                entry.busy = true;
                entry.last_attempt = Some(Instant::now());
                should_fetch = true;
            }
            entry.snapshot(now_unix)
        };

        if should_fetch {
            let entries_bg = Arc::clone(&self.entries);
            let city_bg = key.clone();
            let spawn = std::thread::Builder::new()
                .name("lumasync-weather".into())
                .spawn(move || {
                    let res = fetch_weather_http(&city_bg);
                    let saved_at = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    if let Ok(data) = res {
                        let path = weather_cache_path(&city_bg);
                        if let Some(p) = path.parent() {
                            let _ = std::fs::create_dir_all(p);
                        }
                        let payload = CachedWeather {
                            saved_at,
                            data: data.clone(),
                        };
                        if let Ok(j) = serde_json::to_string(&payload) {
                            if std::fs::write(&path, j).is_ok() { crate::diagnostics::trim_weather(&cache_dir()); }
                        }
                        if let Ok(mut map) = entries_bg.lock() {
                            if let Some(e) = map.get_mut(&city_bg) {
                                e.data = Some(data);
                                e.last_success = saved_at;
                                e.busy = false;
                            }
                        }
                    } else if let Ok(mut map) = entries_bg.lock() {
                        if let Some(e) = map.get_mut(&city_bg) {
                            e.busy = false;
                        }
                    }
                });
            if spawn.is_err() {
                let mut map = self.entries.lock().ok()?;
                let entry = map.get_mut(&key)?;
                entry.busy = false;
                return Some(entry.snapshot(now_unix));
            }
        }

        Some(result)
    }
}

// ---------------------------------------------------------------------------
// Native WinRT SMTC Media + Album Art + LRCLIB Synced Lyrics
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MediaSnapshot {
    pub app_name: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub status: String,
    pub timeline: Option<MediaTimeline>,
    pub cover: Option<Arc<RgbaImage>>,
}

#[derive(Debug, Clone)]
pub struct MediaTimeline {
    elapsed: f64,
    duration: f64,
    rate: f64,
    captured_at: Instant,
}

impl MediaTimeline {
    fn new(start: f64, end: f64, max_seek: f64, position: f64, age: f64, rate: f64) -> Option<Self> {
        let limit = if end > start { end } else { max_seek };
        // Some players publish metadata but leave the entire SMTC timeline at zero.
        if limit <= start || position < start || position > limit {
            return None;
        }
        let duration = limit - start;
        let rate = if rate.is_finite() && rate >= 0.0 { rate } else { 1.0 };
        let remaining = limit - position;
        let advance = age.max(0.0) * rate;
        // Ignore uninitialized or stale timestamps from an earlier track.
        let elapsed = position - start + if advance <= remaining + 1.0 { advance } else { 0.0 };
        Some(Self { elapsed, duration, rate, captured_at: Instant::now() })
    }

    pub fn progress(&self) -> (f64, f64) {
        let elapsed = self.elapsed + self.captured_at.elapsed().as_secs_f64() * self.rate;
        (elapsed.min(self.duration), self.duration)
    }
}

pub fn app_display_name(app: &str) -> String {
    match app {
        "MSEdge" | "msedge" => "Microsoft Edge".into(),
        "Spotify" | "Spotify.exe" => "Spotify".into(),
        "QQMusic.exe" => "QQ音乐".into(),
        "cloudmusic.exe" => "网易云音乐".into(),
        "KuGou.exe" => "酷狗音乐".into(),
        "foobar2000.exe" => "foobar2000".into(),
        "Music.UI.exe" | "Microsoft.Media.Player" => "媒体播放器".into(),
        "chrome.exe" => "Chrome".into(),
        other => {
            if let Some(stripped) = other.strip_suffix(".exe") {
                stripped.to_string()
            } else if other.is_empty() {
                "Windows 媒体".into()
            } else {
                other.to_string()
            }
        }
    }
}

pub fn parse_lrc(text: &str) -> Vec<(f64, String)> {
    let mut lines = Vec::new();
    for raw in text.lines() {
        let mut stamps = Vec::new();
        let mut rest = raw;
        while rest.starts_with('[') {
            let Some(end) = rest.find(']') else { break };
            let tag = &rest[1..end];
            if let Some((m_str, s_part)) = tag.split_once(':') {
                if let Ok(mins) = m_str.parse::<u32>() {
                    let s_norm = s_part.replace(':', ".");
                    if let Ok(secs) = s_norm.parse::<f64>() {
                        stamps.push(mins as f64 * 60.0 + secs);
                        rest = &rest[end + 1..];
                        continue;
                    }
                }
            }
            break;
        }
        let lyric = rest.trim().to_string();
        if !lyric.is_empty() {
            for ts in stamps {
                lines.push((ts, lyric.clone()));
            }
        }
    }
    lines.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    lines
}

pub fn current_lyric(lines: &[(f64, String)], position: f64) -> Option<&str> {
    if lines.is_empty() {
        return None;
    }
    let idx = lines.partition_point(|(ts, _)| *ts <= position);
    if idx == 0 {
        None
    } else {
        Some(&lines[idx - 1].1)
    }
}

struct LyricsCache {
    map: HashMap<(String, String), Option<Vec<(f64, String)>>>,
    failed: HashMap<(String, String), Instant>,
    inflight: HashSet<(String, String)>,
}

pub struct MediaTelemetry {
    demand: std::sync::mpsc::SyncSender<()>,
    current: Arc<Mutex<Option<MediaSnapshot>>>,
    lyrics: Arc<Mutex<LyricsCache>>,
}

#[cfg(windows)]
fn read_thumbnail_rgba(
    props: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties,
) -> Option<RgbaImage> {
    use windows::Storage::Streams::{DataReader, IRandomAccessStreamWithContentType};
    let thumb_ref = props.Thumbnail().ok()?;
    let stream: IRandomAccessStreamWithContentType = thumb_ref.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > 4 * 1024 * 1024 {
        return None;
    }
    let input = stream.GetInputStreamAt(0).ok()?;
    let reader = DataReader::CreateDataReader(&input).ok()?;
    let loaded = reader.LoadAsync(size as u32).ok()?.get().ok()?;
    if loaded == 0 {
        return None;
    }
    let mut bytes = vec![0u8; loaded as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    // Crop before scaling. The card needs exactly 112 × 112 pixels at 2×.
    let side = img.width().min(img.height());
    if side == 0 { return None; }
    let square = img.crop_imm((img.width() - side) / 2, (img.height() - side) / 2, side, side);
    Some(square.resize_exact(224, 224, image::imageops::FilterType::Lanczos3).to_rgba8())
}

#[cfg(windows)]
fn query_smtc_once(last_cover: &mut (String, Option<Arc<RgbaImage>>, Instant)) -> Option<MediaSnapshot> {
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSessionManager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus,
    };
    let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
        .ok()?
        .get()
        .ok()?;
    let sessions = manager.GetSessions().ok()?;
    let mut best: Option<MediaSnapshot> = None;
    let mut best_rank = 99u8;

    for i in 0..sessions.Size().unwrap_or(0) {
        let Ok(session) = sessions.GetAt(i) else { continue };
        let Ok(playback) = session.GetPlaybackInfo() else { continue };

        let Ok(props_op) = session.TryGetMediaPropertiesAsync() else { continue };
        let Ok(props) = props_op.get() else { continue };

        let title = props.Title().map(|s| s.to_string()).unwrap_or_default();
        let artist = props.Artist().map(|s| s.to_string()).unwrap_or_default();
        if title.is_empty() && artist.is_empty() {
            continue;
        }
        let album = props.AlbumTitle().map(|s| s.to_string()).unwrap_or_default();
        let app = session
            .SourceAppUserModelId()
            .map(|s| s.to_string())
            .unwrap_or_default();
        let status_enum = playback
            .PlaybackStatus()
            .unwrap_or(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Closed);
        let status = match status_enum {
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing => "Playing",
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused => "Paused",
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Stopped => "Stopped",
            _ => "Other",
        };
        let rank = match (status == "Playing", !title.is_empty()) {
            (true, true) => 0,
            (true, false) => 1,
            (false, true) => 2,
            (false, false) => 3,
        };
        if rank >= best_rank {
            continue;
        }
        best_rank = rank;
        let cover_key = format!("{app}|{title}|{artist}|{album}");
        let cover = if last_cover.0 == cover_key
            && (last_cover.1.is_some() || last_cover.2.elapsed() < Duration::from_secs(5))
        {
            last_cover.1.clone()
        } else {
            // Fit artwork once per track instead of cloning and resampling on every frame.
            let fetched = read_thumbnail_rgba(&props).map(Arc::new);
            last_cover.0 = cover_key;
            last_cover.1 = fetched.clone();
            last_cover.2 = Instant::now();
            fetched
        };
        let timeline = session.GetTimelineProperties().ok().and_then(|t| {
            let seconds = |ticks: i64| ticks as f64 / 10_000_000.0;
            let start = t.StartTime().map(|v| seconds(v.Duration)).unwrap_or(0.0);
            let end = t.EndTime().map(|v| seconds(v.Duration)).unwrap_or(start);
            let max_seek = t.MaxSeekTime().map(|v| seconds(v.Duration)).unwrap_or(start);
            let position = seconds(t.Position().ok()?.Duration);
            let rate = if status == "Playing" {
                playback.PlaybackRate().and_then(|v| v.Value()).unwrap_or(1.0)
            } else {
                0.0
            };
            // WinRT timestamps count 100 ns ticks since 1601, unlike Unix time.
            let age = t.LastUpdatedTime().ok().filter(|v| v.UniversalTime > 0)
                .and_then(|v| Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs_f64()
                    - seconds(v.UniversalTime - 116_444_736_000_000_000)))
                .unwrap_or(0.0);
            MediaTimeline::new(start, end, max_seek, position, age, rate)
        });

        best = Some(MediaSnapshot {
            app_name: app_display_name(&app),
            title,
            artist,
            album,
            status: status.into(),
            timeline,
            cover,
        });
    }
    best
}

impl MediaTelemetry {
    pub fn start() -> Arc<Self> {
        let current = Arc::new(Mutex::new(None));
        let lyrics = Arc::new(Mutex::new(LyricsCache {
            map: HashMap::new(),
            failed: HashMap::new(),
            inflight: HashSet::new(),
        }));
        let current_bg = Arc::clone(&current);
        // Coalesce preview and broadcast requests. Sleep indefinitely between active pages.
        let (demand, requests) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("lumasync-smtc".into())
            .spawn(move || {
                #[cfg(windows)]
                unsafe {
                    let _ = windows::Win32::System::Com::CoInitializeEx(
                        None,
                        windows::Win32::System::Com::COINIT_MULTITHREADED,
                    );
                }
                let mut last_cover = (String::new(), None, Instant::now());
                while requests.recv().is_ok() {
                    #[cfg(windows)]
                    let snap = query_smtc_once(&mut last_cover);
                    #[cfg(not(windows))]
                    let snap: Option<MediaSnapshot> = None;
                    if let Ok(mut guard) = current_bg.lock() {
                        *guard = snap;
                    }
                    std::thread::sleep(Duration::from_millis(800));
                }
            })
            .ok();
        Arc::new(Self { demand, current, lyrics })
    }

    pub fn request_sample(&self) {
        let _ = self.demand.try_send(());
    }

    pub fn is_empty(&self) -> bool {
        self.request_sample();
        self.current.lock().is_ok_and(|snap| snap.is_none())
    }

    pub fn snapshot(&self) -> Option<MediaSnapshot> {
        self.request_sample();
        self.current.lock().ok().and_then(|g| g.clone())
    }

    pub fn lyric_for(&self, title: &str, artist: &str, duration: f64, position: f64) -> Option<String> {
        if title.trim().is_empty() || artist.trim().is_empty() {
            return None;
        }
        let key = (title.trim().to_lowercase(), artist.trim().to_lowercase());
        let mut spawn = false;
        let cached = {
            let mut lc = self.lyrics.lock().ok()?;
            if let Some(hit) = lc.map.get(&key) {
                hit.clone()
            } else {
                let failed_recently = lc
                    .failed
                    .get(&key)
                    .map(|t| t.elapsed() < Duration::from_secs(60))
                    .unwrap_or(false);
                if !failed_recently && lc.inflight.len() < 4 && !lc.inflight.contains(&key) {
                    lc.inflight.insert(key.clone());
                    spawn = true;
                }
                None
            }
        };
        if spawn {
            let lyrics_bg = Arc::clone(&self.lyrics);
            let t = title.trim().to_string();
            let a = artist.trim().to_string();
            let key_bg = key.clone();
            std::thread::Builder::new()
                .name("lumasync-lyrics".into())
                .spawn(move || {
                    let parsed = (|| -> Option<Vec<(f64, String)>> {
                        let client = reqwest::blocking::Client::builder()
                            .timeout(Duration::from_secs(6))
                            .user_agent(concat!("LumasyncStudio/", env!("CARGO_PKG_VERSION")))
                            .build()
                            .ok()?;
                        let list: Vec<serde_json::Value> = client
                            .get("https://lrclib.net/api/search")
                            .query(&[("track_name", t.as_str()), ("artist_name", a.as_str())])
                            .send()
                            .ok()?
                            .json()
                            .ok()?;
                        let mut cands: Vec<_> = list
                            .into_iter()
                            .filter(|x| x.get("syncedLyrics").and_then(|s| s.as_str()).is_some())
                            .collect();
                        if cands.is_empty() {
                            return None;
                        }
                        if duration > 0.0 {
                            cands.sort_by(|x, y| {
                                let dx = (x.get("duration").and_then(|d| d.as_f64()).unwrap_or(0.0) - duration).abs();
                                let dy = (y.get("duration").and_then(|d| d.as_f64()).unwrap_or(0.0) - duration).abs();
                                dx.partial_cmp(&dy).unwrap_or(std::cmp::Ordering::Equal)
                            });
                        }
                        let lrc = cands[0].get("syncedLyrics")?.as_str()?;
                        let p = parse_lrc(lrc);
                        if p.is_empty() { None } else { Some(p) }
                    })();
                    if let Ok(mut lc) = lyrics_bg.lock() {
                        lc.inflight.remove(&key_bg);
                        match parsed {
                            Some(lines) => {
                                if lc.map.len() >= 64 {
                                    if let Some(old) = lc.map.keys().next().cloned() { lc.map.remove(&old); }
                                }
                                lc.map.insert(key_bg, Some(lines));
                            }
                            None => {
                                lc.failed.retain(|_, t| t.elapsed() < Duration::from_secs(60));
                                if lc.failed.len() >= 64 { lc.failed.clear(); }
                                lc.failed.insert(key_bg, Instant::now());
                            }
                        }
                    }
                })
                .ok();
        }
        cached.and_then(|lines| current_lyric(&lines, position).map(str::to_string))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weather_distinguishes_failure_from_loading_and_stale_cache() {
        assert_eq!(WeatherTelemetry::new().get("  "), WeatherSnapshot::MissingCity);
        let mut entry = WeatherEntry { data: None, busy: true, last_attempt: None, last_success: 100 };
        assert_eq!(entry.snapshot(100), WeatherSnapshot::Loading);
        entry.busy = false;
        assert_eq!(entry.snapshot(100), WeatherSnapshot::Unavailable);
        let data = WeatherData { city: "测试".into(), temperature: 12., high: None, low: None,
            code: 1, kind: "sun".into(), desc: "晴".into() };
        entry.data = Some(data.clone());
        assert_eq!(entry.snapshot(999), WeatherSnapshot::Current(data.clone()));
        assert_eq!(entry.snapshot(1000), WeatherSnapshot::Stale { data: data.clone(), refreshing: false });
        entry.busy = true;
        assert_eq!(entry.snapshot(1001), WeatherSnapshot::Stale { data, refreshing: true });
    }

    #[test]
    #[ignore = "requires a local NVIDIA driver and GPU"]
    fn compare_local_gpu_readers() {
        let direct = crate::nvml::Nvml::open().unwrap().read().unwrap();
        let fallback = poll_nvidia_smi().unwrap();
        println!("GPU readers: {direct:?}, {fallback:?}");
        assert_eq!(direct.name, fallback.name);
        assert_eq!(direct.mem_total_mb, fallback.mem_total_mb);
        assert!((0.0..=100.).contains(&direct.util));
        assert!((direct.temp - fallback.temp).abs() < 10.);
        assert!(direct.mem_used_mb <= direct.mem_total_mb);
    }

    #[test]
    fn missing_and_out_of_range_media_times_are_not_progress() {
        assert!(MediaTimeline::new(0., 0., 0., 0., 0., 1.).is_none());
        assert!(MediaTimeline::new(20., 150., 0., 19., 1., 1.).is_none());
        assert!(MediaTimeline::new(0., 150., 0., 151., 1., 1.).is_none());
    }

    #[test]
    fn media_time_tracks_offsets_pause_rate_and_seek_limit() {
        let paused = MediaTimeline::new(10., 0., 190., 40., 12., 0.).unwrap();
        assert_eq!(paused.progress(), (30., 180.));
        let playing = MediaTimeline::new(10., 190., 0., 40., 2., 1.5).unwrap();
        assert_eq!(playing.elapsed, 33.);
        let stale = MediaTimeline::new(0., 190., 0., 40., 999., 1.).unwrap();
        assert_eq!(stale.elapsed, 40.);
        let ended = MediaTimeline::new(0., 190., 0., 190., 0., 1.).unwrap();
        assert_eq!(ended.progress(), (190., 190.));
    }

    #[test]
    fn parse_lrc_basic() {
        let lrc = "[00:05.00]First line\n[00:12.50]Second line\n";
        let parsed = parse_lrc(lrc);
        assert_eq!(parsed.len(), 2);
        assert_eq!(current_lyric(&parsed, 3.0), None);
        assert_eq!(current_lyric(&parsed, 6.0), Some("First line"));
        assert_eq!(current_lyric(&parsed, 15.0), Some("Second line"));
    }
}
