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

使用 Rust（`egui` / `eframe`）编写的轻量级纯原生 Windows 桌面多源音乐搜索与下载工具。

## 下载与快速开始

1. 前往 [GitHub Releases](https://github.com/ziui1008/Zusic/releases/latest) 页面。
2. 下载单文件绿色版 `Zusic-vX.Y.Z-windows-x86_64.exe` 或压缩包 `Zusic-vX.Y.Z-windows-x86_64.zip`。
3. 可对照 `SHA256SUMS.txt` 校验文件 SHA-256 哈希。
4. 双击 `Zusic.exe` 即可直接运行：单文件免安装、**无控制台黑框**、**不依赖 WebView2 / Electron / 本地网页服务**。

> **开机依赖自检与 FFmpeg 自动安装**：Zusic 启动时会自动检测本地目录与 `ffmpeg.exe` 环境；若检测到缺失 `ffmpeg.exe`（用于无损 HLS `.m3u8` 混流），会自动弹出纯中文原生 **运行环境与依赖检测** 窗口，默认通过国内镜像源（首选 `npmmirror`、`gh-proxy` 次之，免直连 GitHub）流式下载安装至 `%LOCALAPPDATA%\zusic\bin\ffmpeg.exe`（支持实时进度条、取消与设置项开关）。若处于离线或主动取消，程序也会优雅降级为纯本地分片拼接。

## 支持平台

| 音乐平台 | 适配器 ID | 搜索与下载 | 歌单 / 节目单解析 |
| :--- | :--- | :---: | :---: |
| 网易云音乐 | `NeteaseMusicClient` | 支持 | 歌单 |
| QQ 音乐 | `QQMusicClient` | 支持 | 歌单 |
| 酷狗音乐 | `KugouMusicClient` | 支持 | 歌单 |
| 酷我音乐 | `KuwoMusicClient` | 支持 | 歌单 |
| 咪咕音乐 | `MiguMusicClient` | 支持 | 歌单 |
| 千千音乐 | `QianqianMusicClient` | 支持 | 歌单 |
| 哔哩哔哩 | `BilibiliMusicClient` | 支持 | — |
| 喜马拉雅 | `XimalayaMusicClient` | 支持 | 节目单 |

## 核心特性

- **100% 纯原生 Windows 桌面界面（轻量化液态玻璃风格）**：基于 `eframe` / `egui`（`glow`）构建，采用雾面液态玻璃卡片与高对比排版，按需重绘门控（静止空闲 `0 Hz` 重绘、活跃进度最高 `10 Hz`，无重型全屏逐帧模糊）；提供「搜索结果 / 歌单解析 / 下载管理 / 设置」四标签页、180×180 封面预览与 LRU 缓存、中文字体加载、模态弹窗、日志抽屉及 `AppUserModelID`（`Zusic.Desktop`）。
- **多源流式增量搜索与慢源隔离**：8 大内置音源采用单源超时隔离、单曲并发解析、`EndpointHealthTracker` 接口熔断器及 `SearchSourceCompleted` 流式增量回传，快源结果先出，不被慢源拖累阻塞。
- **全流程异步加载进度条**：在多源搜索、歌单/剧集加载、文件下载（含 HLS 分片进度）与启动环境自检/FFmpeg 安装四大异步流程中均提供直观进度条与状态徽章。
- **启动依赖自动检测与安装**：开机自动检测运行目录与 `ffmpeg.exe`，缺失时可在纯原生弹窗中自动从镜像下载并解压至 `%LOCALAPPDATA%\zusic\bin`，支持状态栏快捷入口与设置开关。
- **高并发下载与标签写入流水线**：支持动态并发控制（`Semaphore`）、`.part` 原子写入与重命名、HLS `.m3u8` 分片下载、音频格式探测、LRC 歌词清洗与伴随文件导出，以及基于 `lofty` 的音频标签与封面写入（附带纯 Rust ASF 回退与 `.bak` 失败回滚）。
- **Trait 隔离的网络传输层**：默认采用纯 Rust `reqwest`（`rustls-tls` + `ring`）实现 `HttpTransport` trait；`wreq` TLS 指纹模拟能力通过独立的 `tls-impersonate` Cargo feature 按需启用。
- **清晰易扩展的分层结构**：通过 `SourceRegistry` 与 `SourceAdapterFactory` 可轻松扩展或替换音源适配器。
- **命令行参数支持**：支持 `--help`、`--config <PATH>`、`--log-dir <PATH>` 与 `--withdraw`（用于自定义运行目录与自动化冒烟检查）。

## 工作区架构

Zusic 采用 6 个 crate 分层组织的 Cargo workspace（位于 `crates/`）：

| Crate | 职责 |
| :--- | :--- |
| `zusic-core` | 核心领域模型（`AppConfig`、`SongInfo`）、4 层配置覆盖合并、`EventBus`、`ErrorCode` / `AppError` 与环形缓冲日志 |
| `zusic-net` | `HttpTransport` trait、纯 Rust `ReqwestTransport`、可选 `tls-impersonate` feature、Cookie/Host 工具、LRC 文本清洗与音频探测 |
| `zusic-sources` | 各平台加解密模块、8 个内置音源适配器、歌单/节目单解析器、第三方接口解析与 `SourceRegistry` |
| `zusic-download` | 异步 `DownloadManager`、`HlsDownloader`、`CREATE_NO_WINDOW` `ffmpeg` 静默调用与降级、以及 `TagWriter`（`lofty` + ASF 回退） |
| `zusic-app` | 无头应用服务门面 `ZusicAppService`，统一编排搜索、歌单解析、封面获取与下载任务 |
| `zusic-gui` | 原生 Windows GUI 可执行程序（`Zusic.exe`），基于 `eframe` / `egui`、`rfd` 与 `winres` |

## 从源码构建与测试

### 环境要求

- **Rust 工具链**：`rustc` / `cargo`（Edition 2021；Windows MSVC 或 `x86_64-pc-windows-gnu`）。
- **Windows GNU 构建工具**（若使用 `x86_64-pc-windows-gnu`）：需在 `PATH` 中包含 MinGW-W64 的 `gcc` 与 `windres.exe`。

> **Windows GNU（`x86_64-pc-windows-gnu`）路径提示**：若仓库所在本地路径包含中文或非 ASCII 字符，MinGW `ld.exe` 在 CP936 下读取 `@linker-arguments` 可能报错。建议在构建或测试前将 `CARGO_TARGET_DIR` 设为纯 ASCII 路径：
>
> ```powershell
> $env:CARGO_TARGET_DIR = "C:\cargo-target\zusic"
> ```
>
> （也可在本地 git 忽略的 `.cargo/config.toml` 中配置 `target-dir`。）

### 常用命令

运行全工作区测试：

```powershell
cargo test --workspace
```

构建 Release 单文件桌面程序（`Zusic.exe`）：

```powershell
cargo build --release -p zusic-gui
```

查看命令行参数：

```powershell
.\target\release\Zusic.exe --help
```

支持的 CLI 参数：

- `--help` — 显示帮助信息并退出
- `--config <PATH>` — 指定自定义 `config.json` 配置文件路径
- `--log-dir <PATH>` — 指定运行时日志输出目录
- `--withdraw` — 初始化后直接干净退出（用于自动化冒烟测试）

## 更新日志

版本发布记录与变更说明请参阅 [CHANGELOG.md](CHANGELOG.md)。

## 免责声明

本项目仅用于个人学习、技术研究与桌面端工程实践，请尊重音乐版权并遵守各目标平台的服务条款。

## 开源协议

本项目基于 [MIT License](LICENSE) 开源。
