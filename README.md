# Lumasync Studio

Windows 桌面小屏控制器，适用于 428×140 RGB565 USB 小屏。

[下载 Windows x64 安装版](https://github.com/yunyouren/lumasync-studio/releases/latest/download/LumasyncStudio-Setup.exe) · [下载便携版](https://github.com/yunyouren/lumasync-studio/releases/latest/download/LumasyncStudio-portable.zip) · [版本说明与校验值](https://github.com/yunyouren/lumasync-studio/releases/latest) · [快速开始](#快速开始)

![编辑器预览](docs/assets/editor-wide.png)

图中使用演示数据。左侧选中第 1 页编辑 AI 工作状态，小屏正在播放第 3 页的系统监控。

Lumasync Studio 使用 Rust + Tauri v2，提供内容编辑、串口通信、低功耗轮播、系统监控、待办清单和 AI 工作状态显示。

## 功能演示

### 待办清单

![待办清单](docs/assets/todos.png)

支持添加、编辑、完成、置顶、拖动排序和撤销删除。按回车或 Ctrl+S 确认标题。切页和切换方案会保留未确认的输入，Esc 可放弃输入。

### AI 工作状态

![AI 工作状态](docs/assets/ai-status.png)

支持 Codex、Gemini CLI 和 Antigravity，多会话显示工作中、请求授权、本轮结束和状态未知。

### 系统监控

![系统监控](docs/assets/system-monitor.png)

## 快速开始

两个版本使用相同的主程序，适用于 Windows 10 / 11 x64，需要 [Microsoft Edge WebView2 运行时](https://developer.microsoft.com/microsoft-edge/webview2/)。

| 版本 | 适用场景 | 使用方法 |
| --- | --- | --- |
| [安装版 EXE](https://github.com/yunyouren/lumasync-studio/releases/latest/download/LumasyncStudio-Setup.exe) | 在固定电脑上使用 | 运行 `LumasyncStudio-Setup.exe`，按向导为当前用户安装，可创建桌面快捷方式。 |
| [便携版 ZIP](https://github.com/yunyouren/lumasync-studio/releases/latest/download/LumasyncStudio-portable.zip) | 随身携带、独立配置 | 将整个 ZIP 解压到可写文件夹，保留 `data` 目录，双击 `LumasyncStudio.exe`。 |

当前发布文件未做代码签名。可以在 PowerShell 中使用 `Get-FileHash .\LumasyncStudio-Setup.exe -Algorithm SHA256`，与同一版本的 `.sha256` 文件核对。

1. 连接兼容的小屏设备。
2. 启动程序并选择串口。
3. 点击「添加内容」选择页面。点击左侧卡片编辑内容，橙色边框表示正在编辑，绿色「播放中」表示小屏正在轮播该页。
4. 点击「开始轮播」。选择「跟随轮播」查看最近成功发送给小屏的画面，切回「编辑预览」只看选中页。拖动亮度滑块后松手即可应用。
5. 在「设置」中按需开启开机自启和护屏。自启开关立即生效，其他偏好修改后点击「保存并生效」。

## 安装版升级与卸载

默认位置为 `%LOCALAPPDATA%\Programs\LumasyncStudio`，无需管理员权限。升级前请从托盘退出，运行新版安装包并沿用原目录。已有方案、待办、草稿、插件和设置会保留。请将两个版本放在不同目录，同一时间运行一份。

在 Windows「设置 → 应用 → 已安装的应用」中卸载。卸载程序保留个人数据，会移除指向本副本的标准开机启动项。若已接入 AI 工具，请在卸载前从「管理 AI 接入」中按需移除，卸载程序不修改这些工具的全局配置。

## 便携版携带、升级和备份

便携版通过程序旁的 `data/` 识别。首次启动会生成两份示例方案。偏好设置、方案、待办、暂存草稿、窗口布局、素材、插件和运行缓存均保存在 `data/` 内。在「设置」里可以查看运行模式，在「启动诊断」里可以核对实际数据目录。

- **换电脑**　先从托盘退出，复制整个文件夹，保留程序和 `data/` 的相对位置。新电脑可能需要重选串口。正在运行另一份程序时，先从托盘退出它。
- **带走当前内容**　在安装版或便携版中打开「设置 → 导出个人便携包」，选择一个新 ZIP 文件名。导出会收集全部方案、待办、草稿、窗口布局、设置及相册和壁纸引用的图片，串口重置为自动检测。图片缺失或方案损坏时会中止并提示原因。**个人包里有私人内容，请勿公开分享。**
- **素材**　便携版浏览选择的外部单图会复制到 `data/media/`。相册可以选择复制当前目录中的图片，或继续链接原目录。手填外部路径和链接不会随文件夹移动，换电脑前可以导出个人包归集这些素材。复制的相册是当时的快照。插件、自定义脚本、日志、缓存、回收站、开机自启和 AI 工具的配置不进入个人包。
- **升级**　退出程序并备份 `data/`，用新版公开 ZIP 覆盖解压，或将原 `data/` 复制到新版程序旁。公开包只有 `data/portable.txt` 一项说明文件，不覆盖用户设置和方案。旧版平铺目录首次升级时，会将原目录中的方案和配置复制到 `data/`，保留原文件。旧版外部素材建议先导出个人包。
- **系统接入**　开机自启和 AI 接入仅在当前电脑生效，换电脑后按需重新开启。原位置失效时，可在设置里确认「重新绑定」。旧程序仍存在、路径不可读或属于自定义配置时，不会自动接管。弃用便携版之前，可先在该副本里移除曾开启的接入。
- **访问受限**　请勿从压缩包、只读目录或受限工作区直接运行。若提示拒绝访问，请先退出其他副本，重新解压到普通可写文件夹。无需提升权限。

## 方案保存

页面编辑约 0.3 秒后更新轮播，停止输入约 0.8 秒后自动写入方案。顶部「已保存」表示方案文件已写入。小屏连接和播放情况显示在预览下方。

- 按 Ctrl+S 立即保存方案并确认待办。点击「撤销」或在输入框外按 Ctrl+Z 撤销上一次方案编辑。
- 保存失败时，修改保留在编辑器中。点击「重试」会再次保存失败的内容。方案还可另存副本。
- 重新打开时如有方案草稿，可选择恢复并保存。取消后可在顶部「暂存草稿」中恢复为副本，不会覆盖后来的修改。
- 方案下拉菜单中的「管理方案」支持复制、重命名和删除。切换前会先保存，失败时保留当前方案。
- 待办清单、AI 接入和应用偏好独立于方案。托盘和本机 API 调整的亮度只对本次运行生效，重命名方案不会重置它。
- 本机 API 端口被占用时，偏好设置已写入，服务暂不可用。释放端口后可直接重新保存，也可更换端口。

## 内容与轮播

- `showcase` 展示全部 10 种内置内容。安装向导只在首次建立方案目录时提供示例，升级会保留自定义方案和删除记录。
- 番茄钟首次轮播到该页或手动控制时开始。预览与缩略图只读取计时状态，各方案分别计时。
- 新倒计时默认指向下一个元旦，手动设置的日期会保留。天气更新失败时会标明缓存或暂不可用，程序会自动重试。
- 勾选 AI 的「无活动会话时跳过」后，已结束、中断或长时间未更新的会话不会单独触发自动轮播。仍可手动选页或锁页。

## AI 接入

在「设置」中选择「管理 AI 接入」，也可从「AI 工作状态」页面进入。配置状态与最近收到事件的时间分别显示。接入或移除前会提示确认，配置指向另一份程序时请从原程序管理。

| 来源 | 配置位置 |
| --- | --- |
| Codex | CODEX_HOME/hooks.json，默认在 USERPROFILE/.codex/hooks.json |
| Gemini CLI | USERPROFILE/.gemini/settings.json |
| Antigravity | USERPROFILE/.gemini/config/hooks.json |

接入会修改当前用户的全局 Hooks，所有项目共用。小屏会显示项目目录名和工作状态。接入后请按提示审核 Hooks 并开启新会话，收到事件后再确认工作状态。

## 功耗策略

静态页面只在变化时刷新，时钟按秒或分钟刷新，系统监控按需采集，窗口隐藏后暂停预览。轮播只发送变化的 RGB565 分块。

轮播期间关闭最后一个启用页，或所有页面都符合跳过条件时，小屏会降至零亮度并清屏。重新有可播放内容时，按当前亮度和护屏设置恢复。停止轮播会保留最后一帧。

## 开发与发布

在 Windows x64 上使用 Rust MSVC 工具链、PowerShell、Python、Playwright 和 Edge。构建安装包需要 [Inno Setup 7 x64](https://jrsoftware.org/isdl.php) 及自带的简体中文语言文件。若未自动找到编译器，可用 `$env:ISCC_EXE` 指定 `ISCC.exe` 的完整路径。首次构建前使用 `cargo fetch --manifest-path src-tauri/Cargo.toml --locked` 准备依赖。

~~~powershell
# 编译并验证两个版本，包含安装、升级、卸载、便携迁移和编辑器测试。不会更新本机应用或上传。
.\publish_release.ps1

# 仅制作安装包和便携包，并生成各自的 SHA-256 文件，输出到 cache\packages
.\build_release.ps1 -PackagesOnly

# 只制作便携包，不需要安装包编译器
.\build_release.ps1 -PackagesOnly -SkipSetup
~~~

`.\build_release.ps1` 默认还会更新本机程序和项目旁的便携版。`-SkipInstall` 可跳过更新本机安装版，`-PortableDir` 可指定本地便携版目录。`.\LumasyncStudio.exe --export-portable "D:\备份\我的便携版.zip"` 可导出当前副本已落盘的私人内容，导出不会覆盖同名包。

维护者发布新版本时，先同步版本号、提交并推送相应的 `v主版本.次版本.修订号` 标签。确认 GitHub CLI 指向目标仓库后执行 `.\publish_release.ps1 -Publish`。脚本先生成草稿，核对安装包、便携包和两个校验文件后再公开发布。可用 `-NotesFile` 指定发布说明。不要将个人便携包作为发布附件。

## 许可证

本项目使用 MIT License，详见 LICENSE。
