# Lumasync Studio v3 — Rust + Tauri v2

基于 **Rust + Tauri v2** 完全重构的 Lumasync 428×140 桌面副屏控制软件。工业极简暗黑界面（WebView2）、2× 超采样抗锯齿矢量渲染引擎、5 套全局小屏主题、原生 WinRT 媒体封面同步与极低内存后台托盘常驻。

## 核心特性

- **极简单文件便携版**：编译为单个 `LumasyncStudio.exe`（无 `_internal` Python 运行库目录）；关闭窗口后销毁 WebView2 进程，仅留纯 Rust 后台托盘与串口广播线程。
- **工业极简暗黑 UI**：Windows 11 原生暗色标题栏、CNC 磨砂硬件机身预览框（含环境背光辉光与实时亮度模拟）、缩略图拖拽排序播放列表、现代 Toggle 开关与原生态取色器。
- **2× 抗锯齿渲染与 5 套主题**：基于 `tiny-skia` + `fontdue` 在 `856×280` 矢量画布渲染后降采样至 `428×140` RGB565；支持 **工业碳黑 / OLED 纯黑 / 赛博青紫 / 暖灰纸感 / 自定义壁纸** 与 3 种时钟风格（**几何 / 等宽 / 翻页**）。
- **原生 WinRT 媒体 + 专辑封面**：直接调用 Windows `GlobalSystemMediaTransportControls`（不再启动 PowerShell 子进程），自动读取圆角专辑封面、动态频谱条与 LRCLIB 同步歌词。
- **8 大内置内容程序**：`clock_weather`、`system_monitor`（含非阻塞 NVIDIA GPU 占用/温度/显存）、`now_playing`、`focus_timer`（暂停/重置/跳过）、`countdown`、`ticker`、`custom_card`、`gallery`。
- **外部插件桥接**：将 `.json` 清单放入 `my_plugins/`，通过调用任意外部脚本输出 JSON 卡片或 PNG 图片字节扩展新画面，无需重新编译 Rust。示例见 `examples/hello_plugin.json` 与 `examples/hello_plugin.py`。
- **全天候护屏与自动重连**：USB 断线/休眠自动退避重连、Windows 锁屏自动熄屏或降亮、键鼠空闲降亮、跨午夜定时降亮。
- **双模式开机自启**：同时兼容注册表 `HKCU\...\Run` 与 Windows 启动文件夹 `LumasyncStudio.lnk`（安全软件拦截注册表写入时自动弹出可操作引导）。

## 本机 HTTP 推送 API（`127.0.0.1:18428`）

| 接口 | 方法 | 说明 |
|---|---|---|
| `/api/status` | `GET` | 查询运行状态、固件、当前页、亮度、锁定状态 |
| `/api/notify` | `POST` | 临时插播文字通知卡片（JSON：`title`、`body`、`badge`、`accent`、`duration`） |
| `/api/frame?duration=6` | `POST` | 直接推送 PNG/JPEG/WebP 图片字节到小屏临时显示 |
| `/api/brightness` | `POST` | 设置亮度 `{"value": 0..100}` |
| `/api/page` | `POST` | `{"action":"next"}` 等，支持 `next`、`prev`、`lock`、`unlock`、`toggle_lock`、`select` |
| `/api/broadcast` | `POST` | `{"action":"start"}` 等，支持 `start`、`stop`、`toggle` |

## 启动参数

- `--minimized`：启动后直接进入纯 Rust 系统托盘（不创建前端窗口）。
- `--autostart-broadcast`：启动后自动连接串口并开始轮播。
- `--profile <name>`：指定初始方案名（无需 `.json`）。
- `--selftest`：无界面自检并输出 `studio_selftest.json`。

## 测试与构建

```powershell
# 运行单元测试
cargo test --manifest-path src-tauri/Cargo.toml

# 一键测试 -> Release 编译 -> 部署单文件发行目录 -> 自检 -> 生成 Portable ZIP
.\build_release.ps1
```

> 原 Python 版本保留在工作区 `../lumasync_control/`，作为命令行脚本与协议逆向参考。
