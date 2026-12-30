# Lumasync Studio 3.1

Windows 桌面小屏控制器。Rust 负责渲染、串口和后台轮播，Tauri 负责编辑器和系统托盘。在 856×280 画布绘制，降采样到 428×140 RGB565 后按变化分块发送。

## 日常使用

- 桌面快捷方式和当前用户安装目录统一使用 `%LOCALAPPDATA%\Programs\LumasyncStudio\LumasyncStudio.exe`。托盘图标可能在 Windows 的隐藏图标区。再次双击程序会唤醒已有窗口。
- 编辑文字、颜色或其他属性后，停顿约 300 毫秒会刷新预览。切页或排序保留编辑结果。**应用到轮播**把草稿交给当前轮播，**保存**或 **Ctrl+S** 同时更新方案文件。未应用的草稿不会随普通切页或排序上屏。
- 在 **方案 → 管理** 中可以将当前内容另存为副本、重命名或删除当前方案。重名不会覆盖其他方案。删除后切换到另一个可用方案，原文件保留在 `profiles/.trash/`，可将它复制回上级目录并换一个未使用的文件名。至少保留一个可用方案。
- 切换方案或从界面退出时，未保存的修改会触发提示。关闭到托盘时，无草稿的编辑器会释放 WebView，有草稿时隐藏并挂起。编辑器会在本机暂存当前草稿，重新打开同一方案时可选择恢复。请用保存功能长期保留修改。
- 窗口大小、位置和最大化状态在关闭时保存到 `studio_window.json`。如果原显示器已断开，窗口会在可见屏幕重新打开。
- 点击右上角的连接状态可选择或刷新串口。待机时可以单页上屏，轮播时可以切页和锁页。时钟样式在时钟页的内容设置中调整，对全部时钟页生效。插件目录和重扫入口在 **设置 → 插件管理**。
- 右下角 **启动诊断** 显示当前运行路径、版本、构建编号、串口、自启、系统托盘、本地 API、显卡采集方式和最近异常。待机时可发送演示海报，轮播时可测试通知插播。托盘菜单按实际状态显示开始、停止、锁定或解锁。
- 串口断线后会自动重试。重连前收到的亮度、页面、方案和锁定操作仍按顺序生效。临时通知按有效期显示。锁屏保护、闲置降亮和夜间设置继续优先。

## 内容与资源使用

支持时钟天气、系统监控、正在播放、番茄钟、倒计时、跑马灯、自定义卡片和相册。外部插件示例见 `examples/`，插件清单放在 `my_plugins/`。只启用信任的插件。

- 时钟按下一秒或下一分钟刷新。天气请求进行中会额外检查返回结果。静态相册每两秒核对文件版本，未变化时复用原图。GIF 使用原始帧间隔，零时长按 10 毫秒处理。硬件传输较慢时按时间轴跳过已过期的帧。
- 单文件和单张解码内容各限 64 MiB，单边不超过 8192 像素，GIF 最多 512 帧。超出限制时显示错误卡。解码缓存最多保留 16 项，总计 96 MiB，解码过程有额外临时缓冲。相册最多缓存 8 个来源，每个目录最多读取 4096 张图片。
- 音乐页读取 Windows 媒体会话。播放器未提供有效时间轴时只显示曲目信息和封面。未匹配到同步歌词或尚未到第一句时，歌词行自动隐藏。预览下方的“小屏当前显示”指实际轮播页。
- 系统监控优先使用系统目录中的 NVIDIA NVML，缺失或不可用时回退到 `nvidia-smi`。监控和媒体页按需采集，字体归属、字宽和缩略图按内容复用。
- `studio_startup.log` 和上一份 `.log.1` 各限 512 KiB。天气文件最多 32 个，合计不超过 2 MiB。程序不会因这项清理删除方案、用户图片、插件或浏览器数据。

## 本机 HTTP 推送 API（`127.0.0.1:18428`）

| 接口 | 方法 | 说明 |
|---|---|---|
| `/api/status` | `GET` | 查询运行状态、固件、当前页、亮度、锁定状态 |
| `/api/notify` | `POST` | 临时插播文字通知卡片（JSON：`title`、`body`、`badge`、`accent`、`duration`） |
| `/api/frame?duration=6` | `POST` | 直接推送 PNG/JPEG/WebP 图片字节到小屏临时显示 |
| `/api/brightness` | `POST` | 设置亮度 `{"value": 0..100}` |
| `/api/page` | `POST` | `{"action":"next"}` 等，支持 `next`、`prev`、`lock`、`unlock`、`toggle_lock`、`select` |
| `/api/broadcast` | `POST` | `{"action":"start"}` 等，支持 `start`、`stop`、`toggle` |

## 命令行诊断和控制

在 PowerShell 运行。诊断命令输出 UTF-8 JSON，使用 Windows 会话内的事件和共享内存，不依赖本地 HTTP API。即使程序已经退出也可检查版本和自启配置。

```powershell
$exe = Join-Path $env:LOCALAPPDATA 'Programs\LumasyncStudio\LumasyncStudio.exe'
& $exe --status   | ConvertFrom-Json
& $exe --diagnose | ConvertFrom-Json
```

- `running` 表示主程序是否在运行，`status.running` 表示是否在轮播，`status.connected` 表示串口是否已连接。`tray_ready` 表示系统托盘图标已注册，Windows 仍可将它折叠到隐藏区域。
- `--show` 唤醒主窗口。未运行时打开编辑器，默认不启动轮播。
- `--quit` 正常停止轮播，释放串口并退出。重复调用无副作用。
- `--restart` 等待旧实例正常退出，从调用命令的目录重新加载配置，按保存的静默启动和轮播偏好启动。这两条控制命令适用于脚本，不显示交互确认框。请先保存草稿。
- `--minimized` 启动到托盘，`--autostart-broadcast` 启动后开始轮播，`--profile <name>` 指定不含扩展名的初始方案。可组合使用这三项。
- `--selftest` 单独运行无界面自检，在程序目录生成 `studio_selftest.json`。它检查八个内置程序、卡片和护屏策略，不占用串口。

## 本机发布与回退

在项目根目录运行，使用已安装的 Rust、Windows 构建工具和本地依赖缓存。

```powershell
.\build_release.ps1
```

脚本先测试和编译，在全新目录里自检并核对版本，再把同一个 EXE 发布到当前用户安装目录、工作区的 `LumasyncStudio\` 和 `LumasyncStudio-portable.zip`。压缩包只含 EXE、说明、默认素材和示例，不包含个人配置。更新保留原有方案、插件、壁纸、偏好和开机自启状态。

若旧实例正在运行，脚本确认目标进程后请求正常退出，替换文件，再恢复先前的窗口和轮播状态。3.1 起会检查未保存草稿、托盘和构建编号，恢复当前播放页、亮度和锁定状态。连接过小屏时还会检查重连和首帧。启动检查失败会尝试恢复旧文件并重新启动原版本。没有运行实例时，发布完成后保持退出状态。

- `.\build_release.ps1 -Rollback` 使用安装目录中 `cache\LumasyncStudio.previous.exe` 回退一版，同时重建便携包。保留当前配置，不回退用户数据。两次版本间的切换可逆。
- `-SkipInstall` 仅更新便携版，`-SkipZip` 跳过 ZIP。日常发布建议使用默认参数。
- `cargo test --manifest-path src-tauri/Cargo.toml --locked --offline` 执行 Rust 测试。具备 NVIDIA 驱动的机器可追加 `compare_local_gpu_readers -- --ignored` 比对 NVML 和兼容方案。播放媒体时可追加 `live_media_card -- --ignored --nocapture` 检查时间轴是否可用和封面尺寸。
- `.\tests\release.ps1` 在隔离目录模拟更新和失败回退。关闭主程序后，加上 `-TestRuntime` 可用独立配置验证关闭 HTTP 后的诊断和串口断线状态。如果本机还保留另一份 3.1 或更新的构建，会额外演练真实进程启动检查失败后的回退。
- `python tests/editor.py` 使用 Playwright 和本机 Edge 验证编辑器，测试时通过模拟接口隔离个人数据和串口。

原 Python 项目保留在 `../lumasync_control/`，可供查阅串口协议和脚本示例。
