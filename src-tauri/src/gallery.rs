//! One bounded image cache shared by the editor, thumbnails and the serial worker.
use image::{AnimationDecoder, ImageDecoder, ImageReader, Limits, RgbaImage};
use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

const SCAN: Duration = Duration::from_secs(2);
const MAX_FILES: usize = 4096;
const MAX_SOURCES: usize = 8;
const MAX_DECODED: usize = 16;
const MAX_FRAMES: usize = 512;
const MAX_IMAGE: usize = 64 * 1024 * 1024;
const CACHE_BYTES: usize = 96 * 1024 * 1024;
const BAD_IMAGE: &str = "图片不可用或格式不支持";
const TOO_LARGE: &str = "图片过大或 GIF 帧数超限";

#[derive(PartialEq)]
pub struct Version {
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    changed: Option<i64>,
}

// NTFS ChangeTime also changes when an editor preserves the original last-write time.
#[cfg(windows)]
fn change_time(file: &File) -> Option<i64> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FileBasicInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO,
    };
    let mut info = FILE_BASIC_INFO::default();
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileBasicInfo,
            std::ptr::addr_of_mut!(info).cast(),
            std::mem::size_of_val(&info) as u32,
        )
        .ok()?;
    }
    Some(info.ChangeTime)
}

pub fn version(path: &Path) -> Option<Version> {
    let file = File::open(path).ok()?;
    let m = file.metadata().ok()?;
    Some(Version {
        len: m.len(),
        modified: m.modified().ok(),
        created: m.created().ok(),
        #[cfg(windows)]
        changed: change_time(&file),
        #[cfg(not(windows))]
        changed: None,
    })
}

struct Animation {
    frames: Vec<Arc<RgbaImage>>,
    ends: Vec<Duration>,
    bytes: usize,
}

impl Animation {
    fn select(&self, elapsed: Duration) -> (usize, Duration) {
        if self.frames.len() == 1 {
            return (0, SCAN);
        }
        let length = self.ends.last().unwrap().as_nanos();
        let time = Duration::from_nanos((elapsed.as_nanos() % length) as u64);
        let index = self.ends.partition_point(|end| *end <= time);
        (index, self.ends[index] - time)
    }
}

fn frame_bytes(w: u32, h: u32) -> Result<usize, &'static str> {
    if w == 0
        || h == 0
        || w > 8192
        || h > 8192
        || u64::from(w) * u64::from(h) > (MAX_IMAGE / 4) as u64
    {
        return Err(TOO_LARGE);
    }
    Ok(w as usize * h as usize * 4)
}

fn decode(path: &Path) -> Result<Animation, &'static str> {
    let file = File::open(path).map_err(|_| BAD_IMAGE)?;
    if file.metadata().map_err(|_| BAD_IMAGE)?.len() > MAX_IMAGE as u64 {
        return Err(TOO_LARGE);
    }
    let mut limits = Limits::default();
    limits.max_alloc = Some(CACHE_BYTES as u64);
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    let mut reader = ImageReader::new(BufReader::new(file))
        .with_guessed_format()
        .map_err(|_| BAD_IMAGE)?;
    if reader.format() != Some(image::ImageFormat::Gif) {
        reader.limits(limits);
        let decoder = reader.into_decoder().map_err(|_| BAD_IMAGE)?;
        let (w, h) = decoder.dimensions();
        let bytes = frame_bytes(w, h)?;
        let img = image::DynamicImage::from_decoder(decoder)
            .map_err(|_| BAD_IMAGE)?
            .into_rgba8();
        return Ok(Animation {
            frames: vec![Arc::new(img)],
            ends: vec![],
            bytes,
        });
    }
    let mut gif =
        image::codecs::gif::GifDecoder::new(reader.into_inner()).map_err(|_| BAD_IMAGE)?;
    let (w, h) = gif.dimensions();
    let size = frame_bytes(w, h)?;
    gif.set_limits(limits).map_err(|_| TOO_LARGE)?;
    let cap = (MAX_IMAGE / size).min(MAX_FRAMES);
    let mut frames = vec![];
    let mut ends = vec![];
    let mut time = Duration::ZERO;
    // Do not collect an untrusted animation. Only keep complete, budgeted frames.
    for frame in gif.into_frames() {
        if frames.len() >= cap {
            return Err(TOO_LARGE);
        }
        let frame = frame.map_err(|_| BAD_IMAGE)?;
        let (n, d) = frame.delay().numer_denom_ms();
        let delay = if n == 0 {
            Duration::from_millis(10)
        } else {
            Duration::from_secs_f64(n as f64 / d as f64 / 1000.0)
        };
        time += delay;
        ends.push(time);
        frames.push(Arc::new(frame.into_buffer()));
    }
    if frames.is_empty() {
        return Err(BAD_IMAGE);
    }
    Ok(Animation {
        bytes: frames.len() * size,
        frames,
        ends,
    })
}

struct Source {
    files: Vec<PathBuf>,
    next_scan: Instant,
}

fn scan(path: &Path) -> Vec<PathBuf> {
    if path.is_file() {
        return vec![path.to_owned()];
    }
    let mut files = std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| {
            p.extension().and_then(|s| s.to_str()).is_some_and(|ext| {
                ["png", "jpg", "jpeg", "webp", "bmp", "gif"]
                    .iter()
                    .any(|x| ext.eq_ignore_ascii_case(x))
            }) && p.is_file()
        })
        .take(MAX_FILES)
        .collect::<Vec<_>>();
    files.sort();
    files
}

struct Cached {
    version: Option<Version>,
    checked: Instant,
    used: Instant,
    serial: u64,
    data: Result<Animation, &'static str>,
}

impl Cached {
    fn bytes(&self) -> usize {
        self.data.as_ref().map_or(0, |a| a.bytes)
    }
}

pub struct Sample {
    pub key: (u64, usize),
    pub due: Instant,
    pub image: Result<Arc<RgbaImage>, &'static str>,
}

#[derive(Default)]
pub struct Gallery {
    sources: HashMap<PathBuf, Source>,
    decoded: HashMap<PathBuf, Cached>,
    serial: u64,
}

impl Gallery {
    pub fn sample(&mut self, path: &Path, started: Instant, interval: f64) -> Sample {
        let now = Instant::now();
        if !self.sources.contains_key(path) && self.sources.len() >= MAX_SOURCES {
            let oldest = self
                .sources
                .iter()
                .min_by_key(|(_, s)| s.next_scan)
                .unwrap()
                .0
                .clone();
            self.sources.remove(&oldest);
        }
        let source = self
            .sources
            .entry(path.to_owned())
            .or_insert_with(|| Source {
                files: Vec::new(),
                next_scan: now,
            });
        if now >= source.next_scan {
            source.files = scan(path);
            source.next_scan = now + SCAN;
        }
        let count = source.files.len();
        let mut due = source.next_scan;
        if count == 0 {
            return Sample {
                key: (0, 0),
                due,
                image: Err("相册为空或路径无效"),
            };
        }
        let period = Duration::from_secs_f64(interval.clamp(1., 86400.)).as_nanos();
        let elapsed = now.saturating_duration_since(started).as_nanos();
        let target = &source.files[((elapsed / period) % count as u128) as usize];
        if count > 1 {
            due = due.min(now + Duration::from_nanos((period - elapsed % period) as u64));
        }
        if self
            .decoded
            .get(target)
            .is_none_or(|c| now.duration_since(c.checked) >= SCAN)
        {
            let stamp = version(target);
            if let Some(cached) = self
                .decoded
                .get_mut(target)
                .filter(|c| stamp.is_some() && c.version == stamp)
            {
                cached.checked = now;
            } else {
                self.decoded.remove(target);
                let data = decode(target);
                let size = data.as_ref().map_or(0, |a| a.bytes);
                while self.decoded.len() >= MAX_DECODED
                    || self.decoded.values().map(Cached::bytes).sum::<usize>() + size > CACHE_BYTES
                {
                    let oldest = self
                        .decoded
                        .iter()
                        .min_by_key(|(_, c)| c.used)
                        .unwrap()
                        .0
                        .clone();
                    self.decoded.remove(&oldest);
                }
                self.serial = self.serial.wrapping_add(1);
                self.decoded.insert(
                    target.clone(),
                    Cached {
                        version: stamp,
                        checked: now,
                        used: now,
                        serial: self.serial,
                        data,
                    },
                );
            }
        }
        let cached = self.decoded.get_mut(target).unwrap();
        cached.used = now;
        due = due.min(cached.checked + SCAN);
        match &cached.data {
            Ok(data) => {
                let sample_at = Instant::now();
                let (idx, remaining) = data.select(sample_at.saturating_duration_since(started));
                Sample {
                    key: (cached.serial, idx),
                    due: due.min(sample_at + remaining),
                    image: Ok(data.frames[idx].clone()),
                }
            }
            Err(e) => Sample {
                key: (cached.serial, 0),
                due,
                image: Err(e),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{codecs::gif::GifEncoder, Delay, Frame, Rgba};
    struct Temp(PathBuf);
    impl Temp {
        fn new(name: &str) -> Self {
            let path = std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .join(format!(
                    "lumasync-{name}-{}-{}",
                    std::process::id(),
                    SystemTime::now()
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn gif(p: &Path, delays: &[u32]) {
        let mut enc = GifEncoder::new(File::create(p).unwrap());
        for (i, delay) in delays.iter().enumerate() {
            enc.encode_frame(Frame::from_parts(
                RgbaImage::from_pixel(2, 1, Rgba([i as u8, 1, 2, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(*delay, 1),
            ))
            .unwrap();
        }
    }
    #[test]
    fn irregular_delays_and_bounded_decode() {
        let dir = Temp::new("gif");
        let path = dir.0.join("a.gif");
        gif(&path, &[40, 250, 90]);
        let a = decode(&path).unwrap();
        assert_eq!(a.bytes, 24);
        for (ms, idx, wait) in [
            (0, 0, 40),
            (39, 0, 1),
            (40, 1, 250),
            (289, 1, 1),
            (290, 2, 90),
            (380, 0, 40),
            (460, 1, 210),
        ] {
            assert_eq!(
                a.select(Duration::from_millis(ms)),
                (idx, Duration::from_millis(wait))
            );
        }
        gif(&path, &vec![10; MAX_FRAMES + 1]);
        assert!(matches!(decode(&path), Err(TOO_LARGE)));
        assert!(frame_bytes(8192, 8192).is_err());
        let mut header = std::fs::read(&path).unwrap();
        header[6..10].copy_from_slice(&[255; 4]);
        std::fs::write(&path, header).unwrap();
        assert!(matches!(decode(&path), Err(TOO_LARGE)));
    }
    fn expire(g: &mut Gallery) {
        for s in g.sources.values_mut() {
            s.next_scan -= SCAN;
        }
        for c in g.decoded.values_mut() {
            c.checked -= SCAN;
        }
    }
    #[test]
    fn static_reuse_replace_same_name_and_empty_folder() {
        let dir = Temp::new("photo");
        let file = dir.0.join("same.bmp");
        let write = |v| {
            RgbaImage::from_pixel(2, 2, Rgba([v, 2, 1, 255]))
                .save(&file)
                .unwrap()
        };
        write(11);
        let mut g = Gallery::default();
        let started = Instant::now();
        let first = g.sample(&dir.0, started, 5.);
        let img = first.image.unwrap();
        expire(&mut g);
        let same = g.sample(&dir.0, started, 5.);
        assert!(Arc::ptr_eq(&img, &same.image.unwrap()));
        assert_eq!(same.key, first.key);
        std::thread::sleep(Duration::from_millis(20));
        let before = file.metadata().unwrap().modified().unwrap();
        write(29);
        #[cfg(windows)]
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(before)
            .unwrap();
        expire(&mut g);
        let second = g.sample(&dir.0, started, 5.);
        assert_ne!(first.key, second.key);
        assert_eq!(second.image.unwrap().get_pixel(0, 0)[0], 29);
        std::fs::remove_file(&file).unwrap();
        expire(&mut g);
        assert!(g.sample(&dir.0, started, 5.).image.is_err());
        write(41);
        expire(&mut g);
        assert_eq!(
            g.sample(&dir.0, started, 5.).image.unwrap().get_pixel(0, 0)[0],
            41
        );
    }
    #[test]
    fn bounded_across_many_paths() {
        let dir = Temp::new("limits");
        let mut g = Gallery::default();
        for i in 0..(MAX_DECODED + 4) {
            let path = dir.0.join(format!("{i}.png"));
            RgbaImage::new(4, 4).save(&path).unwrap();
            assert!(g.sample(&path, Instant::now(), 1.).image.is_ok());
        }
        assert_eq!(g.decoded.len(), MAX_DECODED);
        assert_eq!(g.sources.len(), MAX_SOURCES);
    }
}
