# Zusic

[![Latest Release](https://img.shields.io/github/v/release/ziui1008/Zusic?style=flat-square&logo=github&label=release)](https://github.com/ziui1008/Zusic/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/ziui1008/Zusic/total?style=flat-square&logo=github&label=downloads)](https://github.com/ziui1008/Zusic/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/ziui1008/Zusic/ci.yml?branch=main&style=flat-square&logo=githubactions&label=CI)](https://github.com/ziui1008/Zusic/actions/workflows/ci.yml)
[![Release Build](https://img.shields.io/github/actions/workflow/status/ziui1008/Zusic/release.yml?style=flat-square&logo=githubactions&label=release%20build)](https://github.com/ziui1008/Zusic/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/github/license/ziui1008/Zusic?style=flat-square)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%20x64-0078D6?style=flat-square&logo=windows)](https://github.com/ziui1008/Zusic/releases/latest)
[![Rust](https://img.shields.io/badge/rust-2021%2B-orange?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![Stars](https://img.shields.io/github/stars/ziui1008/Zusic?style=flat-square&logo=github)](https://github.com/ziui1008/Zusic/stargazers)
[![Last Commit](https://img.shields.io/github/last-commit/ziui1008/Zusic?style=flat-square)](https://github.com/ziui1008/Zusic/commits/main)

简体中文 | [English](README.eng.md)

使用 Rust（`egui` / `eframe` + `rodio`）编写的轻量级纯原生 Windows 桌面多源音乐搜索、试听与无损下载应用。

## 下载与快速开始

1. 前往 [GitHub Releases](https://github.com/ziui1008/Zusic/releases/latest) 页面。
2. 下载单文件绿色版 `Zusic-vX.Y.Z-windows-x86_64.exe` 或压缩包 `Zusic-vX.Y.Z-windows-x86_64.zip`。
3. 可对照 `SHA256SUMS.txt` 校验文件 SHA-256 哈希。
4. 双击 `Zusic.exe` 即可直接运行：单文件免安装、**无控制台黑框**、**不依赖 WebView2 / Electron / 本地网页服务**。

> **Fail-Closed 运行环境自检与 FFmpeg 安装**：Zusic 启动时会自动检测本地目录与 `ffmpeg.exe` 环境（用于 HLS `.m3u8` 无损混流）。缺失时会弹出纯中文原生 **运行环境与依赖检测** 窗口，仅通过固定 SHA-256 校验的镜像源（首选国内 `npmmirror` `b6.0`，回退官方固定 `b6.0`，强制启用 TLS 校验）下载安装至 `%LOCALAPPDATA%\zusic\bin\ffmpeg.exe`（支持进度条、取消与设置开关）。离线或取消时程序也会优雅降级为纯本地分片合并并修正真实文件扩展名。
>
> **Fail-Closed 应用内更新**：设置页内置 GitHub Latest Release 更新检查，升级前强制校验 `SHA256SUMS.txt` 一致后再执行自替换。

## 支持平台

默认启用 **网易云音乐 / QQ 音乐 / 酷我音乐** 三源两阶段极速并发搜索，可在顶栏选源菜单随时切换至全部 8 源或自定义解析源：

| 音乐平台 | 适配器 ID | 搜索 / 试听 / 下载 | 歌单 / 节目单解析 | 官方榜单 & 搜索联想 |
| :--- | :--- | :---: | :---: | :---: |
| 网易云音乐 | `NeteaseMusicClient` | 支持 | 歌单 | 支持 |
| QQ 音乐 | `QQMusicClient` | 支持 | 歌单 | 支持 |
| 酷我音乐 | `KuwoMusicClient` | 支持 | 歌单 | 支持 |
| 酷狗音乐 | `KugouMusicClient` | 支持 | 歌单 | — |
| 咪咕音乐 | `MiguMusicClient` | 支持 | 歌单 | — |
| 千千音乐 | `QianqianMusicClient` | 支持 | 歌单 | — |
| 哔哩哔哩 | `BilibiliMusicClient` | 支持 | — | — |
| 喜马拉雅 | `XimalayaMusicClient` | 支持 | 节目单 | — |

## 核心特性

- **100% 纯原生现代三栏界面与 `0 Hz` 空闲动效**：基于 `eframe` / `egui`（`glow`）构建，提供「搜索结果 / 发现榜单 / 歌单解析 / 下载管理 / 设置」5 大主视图与左侧「我的列表」歌单区；内置浅色/深色双模式、5 色强调皮肤、37 枚自绘矢量图标与封面主色氛围光；动效引擎在空闲/暂停收束后严格保持 `0 Hz` 重绘（零 CPU/GPU 空转）。
- **两阶段极速并发搜索、智能排序与内容发现**：全 8 源支持 `metadata_only` 两阶段懒搜索（流式增量出结果，播放与下载时按需解析直链），默认多维智能排序（关键词匹配度 / 原唱识别 / 翻唱与 30s 试听降权 / 跨源均衡热度）；提供 260ms 防抖三源搜索实时联想、搜索历史胶囊以及网易云/QQ/酷我 9 张官方飙升/热歌/新歌榜单。
- **内建纯 Rust 播放器、双语歌词与原生桌面悬浮歌词**：由 `rodio` + `symphonia` 驱动（MP3 / FLAC / AAC / M4A / OGG / WAV），支持本地文件零内存流式直放、512 MB 有界 LRU 试听磁盘缓存、实时 16 段 Goertzel 频谱、沉浸式双语滚动歌词（「译」一键开关 + 手动滚动暂挂）、原生透明置顶桌面悬浮歌词（鼠标穿透锁 / 配色 / 透明度 / 单双行持久化）、播放失败静默跨源并发回退以及音频输出设备热切换。
- **Windows 桌面常驻闭环**：原生 Win32 系统托盘（最小化到托盘后台连播、动态中文右键菜单、`TaskbarCreated` 资源管理器重启自恢复）、Windows SMTC 系统媒体控制（锁屏/音量浮层封面与耳机媒体键）、全局热键（`Ctrl+Alt+Space/←/→/L/S`），以及脱敏 `%APPDATA%\zusic\session.json` 队列与断点持久化恢复。
- **本地歌单与多格式互通**：脱敏持久化「我喜欢的音乐」与自定义本地歌单，支持线上解析歌单一键收藏、跨源换源、下一首播放，以及 **JSON / UTF-8 M3U(M3U8) / LX Music `.lxmc`（明文与 zlib 压缩）** 双向导入导出。
- **高并发断点续传下载与标签写入**：动态并发控制（`Semaphore`）、下载音质选择弹窗（无损优先 / 320k / 128k）、暂停/恢复 HTTP `Range`/`If-Range` 断点续传、自定义下载命名模板（`{title}`/`{artist}`/`{album}`/`{source}`/`{id}` 与 `/` 子目录）与重名冲突策略（重命名/跳过/覆盖）、HLS `.m3u8` 分片下载（AES-CBC 解密）、`lofty` 元数据与封面写入（MP4 WebP 封面自动转 PNG + 纯 Rust ASF 回退）及脱敏下载历史。
- **自定义解析源、端点健康监控与隐私安全**：支持声明式 JSON 模板自定义解析源与一键测试，内置 `EndpointHealthTracker` 实时延迟/成功率/熔断诊断与单点重置面板；全链路纯 Rust `rustls` + `ring`、严格 Cookie 分区隔离、历史/歌单/会话均严格脱敏不存直链或凭据。
- **命令行参数支持**：支持 `--help`、`--version`、`--config <PATH>`、`--log-dir <PATH>` 与 `--withdraw`（用于自定义运行目录与自动化冒烟检查）。

## 工作区架构

Zusic 采用严格单向依赖 DAG 的 6-Crate Cargo Workspace（位于 `crates/`）：

| Crate | 职责 |
| :--- | :--- |
| `zusic-core` | 领域模型（`AppConfig`、`SongInfo`、`PlaybackSnapshot`）、双语 `lrc` 解析、脱敏持久化（`history` / `playlists` JSON·M3U·`.lxmc` / `session`）、4 层配置覆盖合并、`EventBus` 与轮转日志 |
| `zusic-net` | `HttpTransport` trait、纯 Rust `ReqwestTransport`（`rustls` + `ring`）、分区 Cookie 隔离、RAII `EndpointHealthTracker` 熔断与实时延迟统计、`AudioProbe` |
| `zusic-sources` | 平台加解密与 QQ QIMEI 磁盘缓存、8 个内置音源（两阶段懒搜索 + 音质分级解析）、6 平台歌单/节目单、三源官方榜单与搜索联想（`discover`）及声明式自定义解析源（`custom_resolver`） |
| `zusic-download` | 异步断点续传 `DownloadManager`（命名模板与冲突策略）、`HlsDownloader`、Fail-Closed FFmpeg `EnvManager`（`CREATE_NO_WINDOW`）及 `TagWriter`（`lofty` + WebP→PNG + ASF 回退） |
| `zusic-app` | 无头服务门面 `ZusicAppService`、纯 Rust `AudioPlayer`（流式直放 / 16 段 Goertzel 频谱 / 输出设备热切换）、LRU `PreviewAudioCache`、静默跨源回退与 Fail-Closed `updater` |
| `zusic-gui` | 纯原生 Windows GUI（`Zusic.exe`，`eframe` / `egui`、`desktop_shell` Win32 托盘 / `souvlaki` SMTC / 全局热键、`desktop_lyrics`、动效引擎与 5 大功能页签） |

## 从源码构建与测试

### 环境要求

- **Rust 工具链**：`rustc` / `cargo`（Edition 2021；`x86_64-pc-windows-msvc` 或 `x86_64-pc-windows-gnu`）。
- **Windows GNU 构建工具**（若使用 `x86_64-pc-windows-gnu`）：需在 `PATH` 中包含 MinGW-W64 的 `gcc` 与 `windres.exe`。

> **Windows GNU（`x86_64-pc-windows-gnu`）路径提示**：若仓库所在本地路径包含中文或非 ASCII 字符，MinGW `ld.exe` 在 CP936 下读取 `@linker-arguments` 可能报错。建议在构建或测试前将 `CARGO_TARGET_DIR` 设为纯 ASCII 路径：
>
> ```powershell
> $env:CARGO_TARGET_DIR = "C:\cargo-target\zusic"
> ```
>
> （也可在本地 git 忽略的 `.cargo/config.toml` 中配置 `target-dir`。）

### 常用命令

格式检查、零警告静态检查与全量测试：

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
```

构建 Release 单文件桌面程序（`Zusic.exe`）：

```powershell
cargo build --release -p zusic-gui
```

查看版本号与命令行参数：

```powershell
.\target\release\Zusic.exe --version
.\target\release\Zusic.exe --help
```

支持的 CLI 参数：

- `--help` / `-h` — 显示帮助信息并退出
- `--version` / `-V` — 显示版本号并退出
- `--config <PATH>` — 指定自定义 `config.json` 配置文件路径
- `--log-dir <PATH>` — 指定运行时日志输出目录
- `--withdraw` — 初始化后直接干净退出（用于自动化冒烟测试）

## 更新日志

版本发布记录与变更说明请参阅 [CHANGELOG.md](CHANGELOG.md)。

## 免责声明

本项目仅用于个人学习、技术研究与桌面端工程实践，请尊重音乐版权并遵守各目标平台的服务条款。

## 开源协议

本项目基于 [MIT License](LICENSE) 开源。
