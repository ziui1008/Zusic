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

[简体中文](README.md) | English

A lightweight, pure native Windows desktop multi-source music search and download application written in Rust (`egui` / `eframe`).

## Download & Quick Start

1. Go to [GitHub Releases](https://github.com/ziui1008/Zusic/releases/latest).
2. Download either the standalone portable executable `Zusic-vX.Y.Z-windows-x86_64.exe` or the archive `Zusic-vX.Y.Z-windows-x86_64.zip`.
3. Optionally verify the file checksum against `SHA256SUMS.txt`.
4. Double-click `Zusic.exe` to run directly — single-file portable execution with **no installer**, **no console window**, and **no WebView2 / Electron / browser runtime**.

> **Automatic Environment & FFmpeg Check**: On startup, Zusic automatically inspects local runtime directories and checks whether `ffmpeg.exe` is available (for lossless HLS `.m3u8` transmuxing). If `ffmpeg.exe` is missing, Zusic opens a native Simplified Chinese **运行环境与依赖检测** modal and automatically downloads/installs `ffmpeg.exe` into `%LOCALAPPDATA%\zusic\bin\ffmpeg.exe` via Mainland China friendly mirrors (`npmmirror` primary + `gh-proxy` secondary, with live progress and toggle options in Settings). If offline or cancelled, Zusic gracefully falls back to native segment assembly.

## Supported Platforms

| Platform | Adapter ID | Search & Download | Playlist / Episodes |
| :--- | :--- | :---: | :---: |
| NetEase Cloud Music | `NeteaseMusicClient` | Yes | Playlist |
| QQ Music | `QQMusicClient` | Yes | Playlist |
| Kugou Music | `KugouMusicClient` | Yes | Playlist |
| Kuwo Music | `KuwoMusicClient` | Yes | Playlist |
| Migu Music | `MiguMusicClient` | Yes | Playlist |
| Qianqian Music | `QianqianMusicClient` | Yes | Playlist |
| Bilibili | `BilibiliMusicClient` | Yes | — |
| Ximalaya | `XimalayaMusicClient` | Yes | Episodes |

## Features

- **Pure Native Windows Desktop GUI (Liquid Glass)**: Built with `eframe` / `egui` (`glow`), featuring frosted Liquid Glass cards and toolbars (`0 Hz` idle repaint, active-only `10 Hz` progress gating — zero heavy full-screen blur), Search, Playlist Parser, Downloads Manager, and Settings tabs, 180×180 album artwork preview with LRU cache, CJK/symbol font loading, modal dialogs, log drawer, and Windows `AppUserModelID` (`Zusic.Desktop`) + embedded `.ico` / `VERSIONINFO`.
- **Fast Incremental Multi-Source Search & Circuit Breaker**: Streams results per source via `SearchSourceCompleted` with per-source timeout isolation (`source_search_timeout_s`), bounded concurrent track resolution across all 8 sources, fast-fail audio probing, and `EndpointHealthTracker` circuit breakers so slow or offline endpoints never block fast sources.
- **Full-Flow Async Progress Bars**: Live progress bars and status badges across multi-source search, playlist/episode loading, downloads (including HLS segment tracking), and startup FFmpeg environment check/install.
- **Startup Dependency Auto-Setup**: Checks runtime paths and `ffmpeg.exe` availability at startup; automatically downloads, extracts (pure Rust `zip`), and verifies `ffmpeg.exe` into `%LOCALAPPDATA%\zusic\bin` when missing, with status bar indicator and Settings toggles.
- **Concurrent Download & Tagging Pipeline**: Async `DownloadManager` with dynamic concurrency (`Semaphore`), atomic `.part` write/rename, HLS `.m3u8` segment downloader, audio format probing, `.lrc` lyrics cleaning & sidecar export, and metadata/cover tagging via `lofty` (plus pure-Rust ASF fallback for WMA and `.bak` rollback).
- **Trait-Isolated Transport Layer**: Uses pure-Rust `reqwest` (`rustls-tls` + `ring`) behind the `HttpTransport` trait by default, with optional `wreq` TLS impersonation isolated behind the `tls-impersonate` Cargo feature.
- **Extensible Registry**: Built-in adapters can be extended or replaced cleanly via `SourceRegistry` and `SourceAdapterFactory`.
- **CLI Support**: Supports `--help`, `--config <PATH>`, `--log-dir <PATH>`, and `--withdraw` for custom runtime paths and automated smoke checks.

## Workspace Architecture

Zusic is organized as a 6-crate Cargo workspace under `crates/`:

| Crate | Responsibility |
| :--- | :--- |
| `zusic-core` | Core domain models (`AppConfig`, `SongInfo`), 4-layer config override merge, `EventBus`, `ErrorCode` / `AppError`, and structured ring-buffer logging |
| `zusic-net` | `HttpTransport` trait, `ReqwestTransport` (`rustls`), optional `tls-impersonate` feature, cookies, host routing, LRC/text normalization, and audio probing |
| `zusic-sources` | Platform crypto modules, 8 built-in source adapters, playlist/episode parsers, third-party endpoint parsers, and `SourceRegistry` |
| `zusic-download` | Async `DownloadManager`, `HlsDownloader`, `CREATE_NO_WINDOW` `ffmpeg` integration with graceful fallback, and `TagWriter` (`lofty` + ASF fallback) |
| `zusic-app` | Headless `ZusicAppService` facade bridging UI requests, source queries, cover fetching, and download orchestration |
| `zusic-gui` | Native Windows GUI binary (`Zusic.exe`) powered by `eframe` / `egui`, `rfd`, and `winres` |

## Build & Test

### Prerequisites

- **Rust Toolchain**: `rustc` / `cargo` (edition 2021; `x86_64-pc-windows-msvc` or `x86_64-pc-windows-gnu`).
- **Windows GNU Build Tools** (when using `x86_64-pc-windows-gnu`): MinGW-W64 `gcc` and `windres.exe` on `PATH`.

> **Note for Windows GNU (`x86_64-pc-windows-gnu`) users**: If you clone this repository into a path containing non-ASCII characters, MinGW `ld.exe` may fail when reading `@linker-arguments` under CP936. Set `CARGO_TARGET_DIR` to an ASCII-only path before building or testing:
>
> ```powershell
> $env:CARGO_TARGET_DIR = "C:\cargo-target\zusic"
> ```
>
> (Alternatively, configure `target-dir` in a local, gitignored `.cargo/config.toml`.)

### Commands

Run the full workspace test suite:

```powershell
cargo test --workspace
```

Build the release Windows GUI binary (`Zusic.exe`):

```powershell
cargo build --release -p zusic-gui
```

Inspect CLI flags:

```powershell
.\target\release\Zusic.exe --help
```

Supported CLI options:

- `--help` — Print CLI help and exit
- `--config <PATH>` — Use a custom `config.json` path
- `--log-dir <PATH>` — Write runtime logs to a custom directory
- `--withdraw` — Initialize and exit cleanly for smoke verification

## Changelog

See [CHANGELOG.md](CHANGELOG.md) for version history and release notes.

## Disclaimer

This project is intended strictly for personal learning, technical research, and software engineering practice. Please respect music copyrights and comply with the Terms of Service of all target platforms.

## License

This project is licensed under the [MIT License](LICENSE).
