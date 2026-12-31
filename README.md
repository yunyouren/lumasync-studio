# Lumasync Studio

Windows 桌面小屏控制器，适用于 428×140 RGB565 USB 小屏。

![编辑器预览](docs/assets/editor-wide.png)

Lumasync Studio 使用 Rust + Tauri v2，提供内容编辑、串口通信、低功耗轮播、系统监控、待办清单和 AI 工作状态显示。

## 功能演示

### 待办清单

![待办清单](docs/assets/todos.png)

支持添加、编辑、完成、置顶、拖动排序、撤销删除和自动保存。

### AI 工作状态

![AI 工作状态](docs/assets/ai-status.png)

支持 Codex、Gemini CLI 和 Antigravity，多会话显示工作中、请求授权、本轮结束和状态未知。

### 系统监控

![系统监控](docs/assets/system-monitor.png)

## 快速开始

从 Releases 页面下载便携版，解压后运行 LumasyncStudio.exe。

1. 连接兼容的小屏设备。
2. 启动程序并选择串口。
3. 点击 添加内容 选择页面。
4. 修改后点击 保存方案 或按 Ctrl+S。
5. 在设置中按需开启开机自启和护屏。

编辑内容会自动热更新到当前轮播。保存方案会写入方案文件。

## AI 接入

| 来源 | 配置位置 |
| --- | --- |
| Codex | USERPROFILE/.codex/hooks.json |
| Gemini CLI | USERPROFILE/.gemini/settings.json |
| Antigravity | USERPROFILE/.gemini/config/hooks.json |

接入后请在对应工具中审核 Hooks 配置，并重新启动工具。

## 功耗策略

静态页面只在变化时刷新，时钟按秒或分钟刷新，系统监控按需采集，窗口隐藏后暂停预览，锁屏和睡眠时降低亮度并暂停发送，只发送变化的 RGB565 分块。

## 开发与发布

~~~powershell
cargo test --manifest-path src-tauri/Cargo.toml --locked --offline
python tests/editor.py
.\build_release.ps1
~~~

## 许可证

本项目使用 MIT License，详见 LICENSE。
