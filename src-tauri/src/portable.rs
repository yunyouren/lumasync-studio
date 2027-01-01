//! Local editor recovery and private, relocatable exports. Never include the
//! WebView profile, logs, global hook files, startup entries or release backups.
use crate::settings::{app_root, relative_path, validate_profile_stem, AppSettings, Profile};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use tempfile::NamedTempFile;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

const INFO: &[u8] = include_bytes!("../../docs/portable.txt");
const DRAFTS: &str = "editor_drafts.json";

pub fn is_portable() -> bool {
    app_root() != crate::settings::program_dir()
}

// Migrate only application-owned directories, never junction targets or the
// whole browser cache. The source is retained for older versions.
fn copy_legacy_tree(source: &Path, dest: &Path) -> io::Result<()> {
    if dest.try_exists()? || !source.try_exists()? {
        return Ok(());
    }
    fn copy_files(source: &Path, dest: &Path) -> io::Result<()> {
        if source.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("请先检查目录链接 · {}", source.display()),
            ));
        }
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("请先检查文件链接 · {}", entry.path().display()),
                ));
            }
            let target = dest.join(entry.file_name());
            if meta.is_dir() {
                fs::create_dir(&target)?;
                copy_files(&entry.path(), &target)?;
            } else if meta.is_file() {
                fs::copy(entry.path(), target)?;
            }
        }
        Ok(())
    }
    let parent = dest.parent().expect("migration target has parent");
    fs::create_dir_all(parent)?;
    let staging = tempfile::Builder::new()
        .prefix("import-")
        .tempdir_in(parent)?;
    copy_files(source, staging.path())?;
    fs::rename(staging.path(), dest)
}

// A stock ZIP contains no mutable preferences. Seed a new data directory
// once, or import an older flat portable installation without touching it.
fn init_data(dir: &Path) -> io::Result<()> {
    let data = dir.join("data");
    if !data.try_exists()? {
        return Ok(());
    }
    // Detect read-only media before the editor accepts changes.
    NamedTempFile::new_in(&data)?.close()?;
    let profiles = data.join("profiles");
    if !profiles.try_exists()? {
        let staging = tempfile::Builder::new()
            .prefix("first-run-")
            .tempdir_in(&data)?;
        let old = dir.join("profiles");
        if old.is_dir() {
            for name in [
                "my_plugins",
                "media",
                "cache/webview/EBWebView/Default/Local Storage/leveldb",
            ] {
                copy_legacy_tree(&dir.join(name), &data.join(name))?;
            }
            for entry in fs::read_dir(&old)? {
                let entry = entry?;
                if entry.file_type()?.is_file()
                    && entry
                        .path()
                        .extension()
                        .is_some_and(|s| s.eq_ignore_ascii_case("json"))
                {
                    fs::copy(entry.path(), staging.path().join(entry.file_name()))?;
                }
            }
            for name in [
                "studio_settings.json",
                "studio_window.json",
                DRAFTS,
                "todos.json",
            ] {
                let path = dir.join(name);
                if path.is_file() && !data.join(name).exists() {
                    let mut tmp = NamedTempFile::new_in(&data)?;
                    io::copy(&mut File::open(path)?, tmp.as_file_mut())?;
                    tmp.persist_noclobber(data.join(name))?;
                }
            }
        } else {
            fs::write(
                staging.path().join("default.json"),
                include_bytes!("../../profiles/default.json"),
            )?;
            fs::write(
                staging.path().join("showcase.json"),
                include_bytes!("../../profiles/showcase.json"),
            )?;
        }
        fs::rename(staging.path(), &profiles)?;
    }
    fs::create_dir_all(&profiles)?;
    fs::create_dir_all(data.join("my_plugins"))?;
    Ok(())
}

pub const LOCATION_HINT: &str =
    "请先退出托盘里的其他副本，将整个压缩包解压到普通可写文件夹后重试。无需更改系统权限。";

pub fn prepare() -> Result<(), String> {
    let dir = crate::settings::program_dir();
    init_data(&dir).map_err(|e| {
        format!(
            "无法初始化便携数据。请将整个软件解压到可写目录后重试。{} · {e}",
            dir.display()
        )
    })
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Drafts {
    profiles: BTreeMap<String, Draft>,
    deferred: Vec<Draft>,
    todo: Option<TodoDraft>,
}

#[derive(Serialize, Deserialize)]
struct Draft {
    profile: Profile,
    #[serde(default)]
    index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    stem: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct TodoDraft {
    id: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    original: Option<String>,
}

impl Drafts {
    fn empty(&self) -> bool {
        self.profiles.is_empty() && self.deferred.is_empty() && self.todo.is_none()
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| format!("无法解析 {} · {e}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("无法读取 {} · {e}", path.display())),
    }
}

#[tauri::command]
pub fn read_drafts() -> Result<Drafts, String> {
    Ok(read_json(&app_root().join(DRAFTS))?.unwrap_or_default())
}

fn save_drafts(root: &Path, drafts: &Drafts) -> Result<(), String> {
    let path = root.join(DRAFTS);
    let write = || -> io::Result<()> {
        if drafts.empty() {
            return match fs::remove_file(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                other => other,
            };
        }
        let mut tmp = NamedTempFile::new_in(root)?;
        serde_json::to_writer(tmp.as_file_mut(), drafts)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&path)?;
        Ok(())
    };
    write().map_err(|e| format!("草稿文件写入失败 · {e}"))
}

#[tauri::command]
pub fn store_drafts(drafts: Drafts) -> Result<(), String> {
    save_drafts(&app_root(), &drafts)
}

fn path_error(path: &Path) -> impl FnOnce(io::Error) -> String + '_ {
    move |err| format!("无法读取 {} · {err}", path.display())
}

// Windows also accepts drive-relative and root-relative paths. Never take
// a process working directory, parent traversal or device as an export source.
fn media_source(root: &Path, raw: &str) -> Result<PathBuf, String> {
    let path = Path::new(raw.trim());
    if path.file_name().is_none()
        || path.components().any(|c| match c {
            Component::Normal(name) => name.to_string_lossy().contains(':'),
            Component::CurDir => false,
            Component::RootDir | Component::Prefix(_) => !path.is_absolute(),
            Component::ParentDir => true,
        })
    {
        return Err(format!("请选择具体的图片或相册目录 · {raw}"));
    }
    let source = root.join(path);
    if source == root || source.parent().is_none() || root.starts_with(&source) {
        return Err(format!("请使用单独的相册目录 · {raw}"));
    }
    Ok(source)
}

// Match the gallery's non-recursive scan. Never include documents, hidden
// junction targets, or arbitrary files named by a plugin field.
fn media_files(path: &Path, allow_folder: bool) -> Result<(bool, Vec<PathBuf>), String> {
    for parent in path.ancestors().skip(1).filter(|p| p.parent().is_some()) {
        if parent
            .symlink_metadata()
            .map_err(path_error(parent))?
            .file_attributes()
            & FILE_ATTRIBUTE_REPARSE_POINT.0
            != 0
        {
            return Err(format!(
                "请使用本地素材，目录为链接或重解析点 · {}",
                parent.display()
            ));
        }
    }
    let meta = fs::symlink_metadata(path).map_err(path_error(path))?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(format!(
            "请选用本地原文件，素材为链接或重解析点 · {}",
            path.display()
        ));
    }
    let folder = meta.is_dir();
    let mut files = Vec::new();
    if folder && allow_folder {
        for entry in fs::read_dir(path).map_err(path_error(path))? {
            let entry = entry.map_err(path_error(path))?;
            if !crate::gallery::is_image(&entry.path()) {
                continue;
            }
            let m = entry.metadata().map_err(path_error(&entry.path()))?;
            if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                return Err(format!(
                    "相册包含链接，请先替换为本地图片 · {}",
                    entry.path().display()
                ));
            }
            if m.is_file() {
                files.push(entry.path());
            }
            if files.len() > crate::gallery::MAX_FILES {
                return Err(format!(
                    "相册超过 {} 张，请先拆分再导出",
                    crate::gallery::MAX_FILES
                ));
            }
        }
        files.sort();
    } else if meta.is_file() && crate::gallery::is_image(path) {
        files.push(path.to_owned());
    }
    if files.is_empty() {
        return Err(format!("找不到可带走的图片 · {}", path.display()));
    }
    Ok((folder, files))
}

fn open_image(path: &Path) -> Result<File, String> {
    let mut file = File::open(path).map_err(path_error(path))?;
    let mut header = [0u8; 64];
    let n = file.read(&mut header).map_err(path_error(path))?;
    use image::ImageFormat::{Bmp, Gif, Jpeg, Png, WebP};
    if !matches!(
        image::guess_format(&header[..n]),
        Ok(Png | Jpeg | Gif | Bmp | WebP)
    ) {
        return Err(format!("图片格式无效 · {}", path.display()));
    }
    io::Seek::rewind(&mut file).map_err(path_error(path))?;
    Ok(file)
}

fn filename(path: &Path) -> Result<&str, String> {
    path.file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.contains(['/', '\\', ':']))
        .ok_or_else(|| format!("文件名无效 · {}", path.display()))
}

fn collect_into(root: &Path, source: &Path, allow_folder: bool) -> Result<String, String> {
    let (folder, files) = media_files(source, allow_folder)?;
    let media = root.join("media");
    fs::create_dir_all(&media).map_err(|e| format!("无法创建素材目录 · {e}"))?;
    let dir = tempfile::Builder::new()
        .prefix(if folder { "album-" } else { "image-" })
        .tempdir_in(&media)
        .map_err(|e| format!("无法创建素材目录 · {e}"))?;
    for file in &files {
        let mut src = open_image(file)?;
        let mut dest = File::create_new(dir.path().join(filename(file)?))
            .map_err(|e| format!("无法创建图片副本 · {e}"))?;
        io::copy(&mut src, &mut dest)
            .and_then(|_| dest.sync_data())
            .map_err(|e| format!("素材复制失败 · {e}"))?;
    }
    let output = if folder {
        dir.path().to_owned()
    } else {
        dir.path().join(filename(source)?)
    };
    let _ = dir.keep();
    Ok(relative_path(root, &output))
}

#[tauri::command]
pub async fn collect_media(path: String, folder: bool) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = app_root();
        let source = media_source(&root, &path)?;
        if source.starts_with(&root) {
            return Ok(relative_path(&root, &source));
        }
        collect_into(&root, &source, folder)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Serialize)]
pub struct ExportSummary {
    path: PathBuf,
    profiles: usize,
    images: usize,
}

struct Package<'a> {
    root: &'a Path,
    zip: ZipWriter<&'a mut File>,
    mapped: HashMap<PathBuf, String>,
    images: usize,
}

impl Package<'_> {
    fn entry(&mut self, name: &str, mut input: impl Read, compress: bool) -> Result<(), String> {
        let method = if compress {
            CompressionMethod::Deflated
        } else {
            CompressionMethod::Stored
        };
        let opts = SimpleFileOptions::default().compression_method(method);
        self.zip
            .start_file(name, opts)
            .map_err(|e| format!("无法打包 {name} · {e}"))?;
        io::copy(&mut input, &mut self.zip).map_err(|e| format!("写入 {name} 失败 · {e}"))?;
        Ok(())
    }

    fn json(&mut self, name: &str, data: &impl Serialize) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(data).map_err(|e| e.to_string())?;
        self.entry(name, bytes.as_slice(), true)
    }

    fn media(&mut self, raw: &str, allow_folder: bool) -> Result<String, String> {
        if raw.trim().is_empty() {
            return Ok(String::new());
        }
        if raw.trim() == "demo_poster.png" {
            return Ok("demo_poster.png".into());
        }
        let source = media_source(self.root, raw)?;
        if let Some(name) = self.mapped.get(&source) {
            if allow_folder || !source.is_dir() {
                return Ok(name.clone());
            }
        }
        let (folder, files) = media_files(&source, allow_folder)?;
        let prefix = format!("media/{:03}", self.mapped.len() + 1);
        for path in files {
            let file = open_image(&path)?;
            self.entry(&format!("data/{prefix}/{}", filename(&path)?), file, false)?;
            self.images += 1;
        }
        let name = if folder {
            prefix
        } else {
            format!("{prefix}/{}", filename(&source)?)
        };
        self.mapped.insert(source, name.clone());
        Ok(name)
    }

    fn relocate(&mut self, profile: &mut Profile) -> Result<(), String> {
        for page in &mut profile.pages {
            if page.program != "gallery" {
                continue;
            }
            if let Some(Value::String(path)) = page.settings.get_mut("path") {
                *path = self
                    .media(path, true)
                    .map_err(|e| format!("{} / {} · {e}", profile.name, page.name))?;
            }
        }
        Ok(())
    }
}

fn export_to(root: &Path, exe: &Path, destination: &Path) -> Result<ExportSummary, String> {
    if !destination
        .extension()
        .is_some_and(|v| v.eq_ignore_ascii_case("zip"))
    {
        return Err("请选择 .zip 文件".into());
    }
    if destination.exists() {
        return Err("目标文件已经存在，请换一个文件名".into());
    }
    let parent = destination.parent().ok_or("请选择保存位置")?;
    let mut tmp =
        NamedTempFile::new_in(parent).map_err(|e| format!("无法在该位置创建便携包 · {e}"))?;
    let resources = exe.parent().ok_or("找不到程序目录")?;
    let (profiles, images) = {
        let mut package = Package {
            root,
            zip: ZipWriter::new(tmp.as_file_mut()),
            mapped: HashMap::new(),
            images: 0,
        };
        package.entry(
            "LumasyncStudio.exe",
            File::open(exe).map_err(path_error(exe))?,
            true,
        )?;
        package.entry("data/portable.txt", INFO, true)?;
        for name in [
            "demo_poster.png",
            "LICENSE",
            "README.md",
            "docs/assets/editor-wide.png",
            "docs/assets/ai-status.png",
            "docs/assets/todos.png",
            "docs/assets/system-monitor.png",
            "examples/hello_plugin.json",
            "examples/hello_plugin.py",
        ] {
            let path = resources.join(name);
            if name != "demo_poster.png" && !path.exists() {
                continue;
            }
            package.entry(
                name,
                File::open(&path).map_err(path_error(&path))?,
                !name.ends_with(".png"),
            )?;
        }

        let mut prefs: AppSettings =
            read_json(&root.join("studio_settings.json"))?.unwrap_or_default();
        // Serial port names belong to the host, never send to an unrelated device.
        prefs.port.clear();
        prefs.wallpaper_path = package.media(&prefs.wallpaper_path, false)?;
        package.json("data/studio_settings.json", &prefs)?;
        for name in ["todos.json", "studio_window.json"] {
            if let Some(data) = read_json::<Value>(&root.join(name))? {
                package.json(&format!("data/{name}"), &data)?;
            }
        }
        if let Some(mut drafts) = read_json::<Drafts>(&root.join(DRAFTS))? {
            for draft in drafts.profiles.values_mut().chain(&mut drafts.deferred) {
                package.relocate(&mut draft.profile)?;
            }
            if !drafts.empty() {
                package.json(&format!("data/{DRAFTS}"), &drafts)?;
            }
        }

        // Account for every profile including disabled pages. An unreadable file
        // is an error, never a silently incomplete "successful" backup.
        let dir = root.join("profiles");
        let mut profiles = 0;
        for entry in fs::read_dir(&dir).map_err(path_error(&dir))? {
            let path = entry.map_err(path_error(&dir))?.path();
            if !path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("json"))
            {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or("方案文件名无法识别")?;
            validate_profile_stem(stem)?;
            let mut profile: Profile = read_json(&path)?.ok_or("导出时方案已被移动，请重试")?;
            package.relocate(&mut profile)?;
            package.json(&format!("data/profiles/{stem}.json"), &profile)?;
            profiles += 1;
        }
        if profiles == 0 {
            return Err("没有可导出的方案，请先保存至少一个方案".into());
        }
        let images = package.images;
        let file = package
            .zip
            .finish()
            .map_err(|e| format!("便携包写入失败 · {e}"))?;
        file.sync_all().map_err(|e| e.to_string())?;
        {
            let mut archive =
                zip::ZipArchive::new(file).map_err(|e| format!("便携包校验失败 · {e}"))?;
            for i in 0..archive.len() {
                let mut entry = archive
                    .by_index(i)
                    .map_err(|e| format!("压缩条目损坏 · {e}"))?;
                let size = io::copy(&mut entry, &mut io::sink())
                    .map_err(|e| format!("文件校验失败 · {e}"))?;
                if size != entry.size() {
                    return Err(format!("压缩包第 {} 项内容不完整", i + 1));
                }
            }
        }
        (profiles, images)
    };
    tmp.persist_noclobber(destination)
        .map_err(|e| format!("保存便携包失败 · {e}"))?;
    Ok(ExportSummary {
        path: destination.to_owned(),
        profiles,
        images,
    })
}

pub fn export(destination: &Path) -> Result<ExportSummary, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    export_to(&app_root(), &exe, destination)
}

#[tauri::command]
pub async fn export_portable() -> Result<Option<ExportSummary>, String> {
    let default_name = format!(
        "LumasyncStudio-个人版-{}.zip",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    );
    let Some(dest) = rfd::AsyncFileDialog::new()
        .set_title("导出个人便携包")
        .set_file_name(default_name)
        .add_filter("ZIP", &["zip"])
        .save_file()
        .await
    else {
        return Ok(None);
    };
    let path = dest.path().to_owned();
    tauri::async_runtime::spawn_blocking(move || export(&path).map(Some))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn workspace() -> tempfile::TempDir {
        tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap()
    }
    fn write(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) {
        let path = path.as_ref();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    const PNG: &[u8] = include_bytes!("../../demo_poster.png");

    #[test]
    fn portable_seed_is_opt_in_and_never_resets_user_content() {
        let test = workspace();
        let dir = test.path();
        init_data(dir).unwrap();
        assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
        let data = dir.join("data");
        fs::create_dir(&data).unwrap();
        init_data(dir).unwrap();
        assert_eq!(
            Profile::load_from(&data.join("profiles"), "showcase")
                .unwrap()
                .pages
                .len(),
            10
        );
        fs::remove_file(data.join("profiles/showcase.json")).unwrap();
        write(data.join("profiles/default.json"), b"custom");
        write(data.join("todos.json"), b"saved");
        init_data(dir).unwrap();
        assert_eq!(
            fs::read(data.join("profiles/default.json")).unwrap(),
            b"custom"
        );
        assert_eq!(fs::read(data.join("todos.json")).unwrap(), b"saved");
        assert!(!data.join("profiles/showcase.json").exists());
        assert!(!dir.join("profiles").exists());
    }

    #[test]
    fn flat_upgrade_preserves_originals_and_copies_only_local_data() {
        let test = workspace();
        let dir = test.path();
        let data = dir.join("data");
        write(data.join("todos.json"), "newer");
        write(dir.join("todos.json"), "older");
        let files = [
            "profiles/工作.json",
            "my_plugins/manifest.json",
            "media/画册/1.png",
            "cache/webview/EBWebView/Default/Local Storage/leveldb/CURRENT",
            "studio_window.json",
            "studio_settings.json",
            DRAFTS,
        ];
        for name in files {
            write(dir.join(name), name);
        }
        write(
            dir.join("cache/webview/EBWebView/Default/Network/Cookies"),
            "not needed",
        );
        write(dir.join("profiles/.trash/old.json"), "trash");
        init_data(dir).unwrap();
        assert_eq!(fs::read(data.join("todos.json")).unwrap(), b"newer");
        for name in files {
            assert_eq!(fs::read(data.join(name)).unwrap(), name.as_bytes());
            assert_eq!(fs::read(dir.join(name)).unwrap(), name.as_bytes());
        }
        assert!(!data.join("profiles/default.json").exists());
        assert!(!data.join("profiles/.trash").exists());
        assert!(!data
            .join("cache/webview/EBWebView/Default/Network")
            .exists());
        write(data.join("profiles/工作.json"), "edited");
        init_data(dir).unwrap();
        assert_eq!(
            fs::read(data.join("profiles/工作.json")).unwrap(),
            b"edited"
        );
    }

    #[test]
    fn drafts_follow_folder_and_clear_only_when_empty() {
        let test = workspace();
        let root = test.path().join("before");
        fs::create_dir(&root).unwrap();
        let mut drafts: Drafts = serde_json::from_value(json!({
            "profiles":{"中文名":{"profile":Profile::default(), "index":2}},
            "deferred":[{"stem":"旧方案", "profile":Profile::default()}],
            "todo":{"id":"test","text":"还没按回车"}
        }))
        .unwrap();
        save_drafts(&root, &drafts).unwrap();
        drafts.profiles.clear();
        save_drafts(&root, &drafts).unwrap();
        let after = test.path().join("新位置");
        fs::rename(&root, &after).unwrap();
        let stored = read_json::<Drafts>(&after.join(DRAFTS)).unwrap().unwrap();
        assert!(stored.profiles.is_empty());
        assert_eq!(stored.deferred[0].stem.as_deref(), Some("旧方案"));
        assert_eq!(stored.todo.unwrap().text, "还没按回车");
        save_drafts(&after, &Drafts::default()).unwrap();
        assert!(!after.join(DRAFTS).exists());
        write(after.join(DRAFTS), b"{");
        assert!(read_json::<Drafts>(&after.join(DRAFTS)).is_err());
        assert_eq!(fs::read(after.join(DRAFTS)).unwrap(), b"{");
    }

    #[test]
    fn collected_images_use_relative_names_and_fail_without_partial_files() {
        let test = workspace();
        let root = test.path().join("data");
        let album = test.path().join("外部照片");
        let photo = album.join("夜色.png");
        write(&photo, PNG);
        let relative = collect_into(&root, &photo, false).unwrap();
        assert!(relative.starts_with("media/image-"));
        write(album.join("ignore.txt"), b"text");
        write(album.join("sub/other.png"), PNG);
        let folder = collect_into(&root, &album, true).unwrap();
        assert_eq!(fs::read_dir(root.join(&folder)).unwrap().count(), 1);
        write(album.join("z.png"), b"not an image");
        assert!(collect_into(&root, &album, true).is_err());
        assert_eq!(fs::read_dir(root.join("media")).unwrap().count(), 2);
        fs::rename(&album, test.path().join("moved")).unwrap();
        assert_eq!(fs::read(root.join(relative)).unwrap(), PNG);
        assert_eq!(fs::read(root.join(folder).join("夜色.png")).unwrap(), PNG);
        for path in [
            ".",
            "..",
            "../secrets",
            "C:folder",
            "/root",
            "photos/a.png:note",
        ] {
            assert!(media_source(&root, path).is_err(), "{path}");
        }
    }

    #[test]
    fn private_zip_moves_album_wallpaper_and_drafts_without_caches_or_host_bindings() {
        let test = workspace();
        let base = test.path();
        let root = base.join("old");
        let exe = root.join("LumasyncStudio.exe");
        write(&exe, "test exe");
        write(root.join("demo_poster.png"), PNG);
        let album = root.join("移动相册");
        let background = root.join("另一个位置/同名.png");
        write(album.join("同名.png"), PNG);
        write(album.join("2.png"), PNG);
        write(&background, PNG);
        for name in [
            "cache/private.txt",
            "profiles/.trash/old.json",
            "my_plugins/local.py",
            "studio_startup.log",
            "hooks.json",
            "移动相册/private.doc",
        ] {
            write(root.join(name), "secret");
        }
        write(root.join("studio_settings.json"), json!({"port":"COM88","wallpaper_path":background,"theme":"wallpaper","last_profile":"工作"}).to_string());
        let profile = json!({"name":"工作","pages":[{"program":"gallery","enabled":false,"settings":{"path":album}}]});
        write(root.join("profiles/工作.json"), profile.to_string());
        write(root.join("todos.json"), r#"[{"title":"完成测试"}]"#);
        write(
            root.join(DRAFTS),
            json!({"profiles":{"工作":{"profile":profile}},
            "deferred":[{"profile":profile,"stem":"之前"}],"todo":{"id":"t","text":"明天"}})
            .to_string(),
        );
        let zip = base.join("随身.zip");
        let summary = export_to(&root, &exe, &zip).unwrap();
        assert_eq!((summary.profiles, summary.images), (1, 3));
        assert!(export_to(&root, &exe, &zip).is_err());
        fs::rename(&root, base.join("source-offline")).unwrap();
        let unpack = base.join("新位置");
        let mut archive = zip::ZipArchive::new(File::open(&zip).unwrap()).unwrap();
        assert!(!archive.file_names().any(|n| [
            "cache",
            "private",
            ".trash",
            "my_plugins",
            "hooks",
            ".log"
        ]
        .iter()
        .any(|part| n.as_ref().unwrap().contains(*part))));
        archive.extract(&unpack).unwrap();
        init_data(&unpack).unwrap();
        let data = unpack.join("data");
        let settings = read_json::<AppSettings>(&data.join("studio_settings.json"))
            .unwrap()
            .unwrap();
        assert!(settings.port.is_empty());
        assert_eq!(settings.last_profile, "工作");
        assert_eq!(fs::read(data.join(&settings.wallpaper_path)).unwrap(), PNG);
        let profile = Profile::load_from(&data.join("profiles"), "工作").unwrap();
        let path = profile.pages[0].settings["path"].as_str().unwrap();
        assert!(path.starts_with("media/"));
        assert_eq!(fs::read_dir(data.join(path)).unwrap().count(), 2);
        assert_eq!(fs::read(data.join(path).join("同名.png")).unwrap(), PNG);
        assert_ne!(
            data.join(path).join("同名.png"),
            data.join(settings.wallpaper_path)
        );
        let drafts = read_json::<Drafts>(&data.join(DRAFTS)).unwrap().unwrap();
        assert_eq!(drafts.deferred[0].profile.pages[0].settings["path"], path);
        assert_eq!(
            drafts.profiles["工作"].profile.pages[0].settings["path"],
            path
        );
        assert_eq!(drafts.todo.unwrap().text, "明天");
        assert!(fs::read_to_string(data.join("todos.json"))
            .unwrap()
            .contains("完成测试"));
        assert!(!data.join("profiles/default.json").exists());
    }

    #[test]
    fn missing_media_or_damaged_profiles_cannot_publish_half_a_backup() {
        let test = workspace();
        let root = test.path();
        let exe = root.join("app.exe");
        write(&exe, "binary");
        write(root.join("demo_poster.png"), PNG);
        let dest = root.join("result.zip");
        for input in [
            "{",
            r#"{"pages":[{"program":"gallery","settings":{"path":"missing.png"}}]}"#,
        ] {
            write(root.join("profiles/default.json"), input);
            let count = fs::read_dir(root).unwrap().count();
            assert!(export_to(root, &exe, &dest).is_err());
            assert!(!dest.exists());
            assert_eq!(fs::read_dir(root).unwrap().count(), count);
        }
    }
}
