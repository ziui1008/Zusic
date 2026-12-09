# Changelog

All notable changes to **Zusic** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.3.0] - 2026-12-09

### Changed
- **8-Source Speed Optimization & Fault Isolation**: Added per-source search timeout isolation (`source_search_timeout_s`, default `15.0s`), incremental per-source result streaming (`SearchSourceCompleted`), bounded concurrent per-track parsing across all 8 adapters, Ximalaya album search expansion caps, Bilibili expired-cookie cleanup and concurrent multi-P parsing, fast-fail probing timeouts (`3.0s` connect / `5.0s` read), and instance-scoped `EndpointHealthTracker` circuit breakers (90s cooldown with half-open single-probe guard).
- **Full-Flow Async Progress Bars**: Added real-time progress bars and status feedback across all 4 main async flows: multi-source search (top bar + per-source pill badges + superseded-request protection), playlist/episode parsing (`PlaylistStarted` / `PlaylistProgress`), downloads (inline + overall progress bars and fixed HLS segment progress), and startup environment/FFmpeg preparation (`EnvCheckProgress`).
- **Liquid Glass UI & 0 Hz Idle Repaint Control**: Upgraded `zusic-gui` with a frosted `#EDF2F8` Liquid Glass backdrop (`paint_liquid_backdrop`), translucent glass cards/toolbars, high-contrast `#141E28` typography, and `glass_progress_bar`. Removed continuous `ui.spinner()` / `.animate(true)` redraw loops and gated repaints via `has_active_async_work()` / `next_repaint_hint()` (0 Hz at idle, capped at 10 Hz only during active async work).

## [0.2.1] - 2026-12-09

### Changed
- **Mainland China Mirror Chain**: Prioritized `npmmirror` (`ffmpeg-static` PE binary) and `gh-proxy.com` ahead of `gyan.dev` so Mainland China users do not need direct GitHub access for FFmpeg auto-installation.
- **Full Simplified Chinese Desktop UI**: Localized all GUI tabs, search/source bars, table headers, modal dialogs, status bar, and validation messages into Simplified Chinese.
- **Startup & Environment Logging**: Added structured startup, environment check, mirror download, and installation logs to `zusic.log` and the GUI log drawer.
- **README**: Placed the Simplified Chinese link before English in both `README.md` and `README.zh-CN.md`.

## [0.2.0] - 2026-12-09

### Added
- **Startup Environment Check & Auto-Installer**: Added `env` status models (`zusic-core`), `env_manager` (`zusic-download`), `ZusicAppService` async check/install APIs (`zusic-app`), and a native `EnvCheckDialog` + status bar button + Settings toggles (`zusic-gui`) to automatically detect missing `ffmpeg.exe` on startup and download/extract/verify it into `%LOCALAPPDATA%\zusic\bin\ffmpeg.exe` (pure-Rust `zip`, mirror fallback, cancellation, zero console windows).
- **Documentation Badges**: Expanded `README.md` and `README.zh-CN.md` with full `flat-square` badges (Release, Downloads, CI, Release Build, License, Platform, Rust, Stars, Last Commit) and documented the automatic environment setup workflow.
- **Automated Tests**: Added offline environment detection, mirror fallback, cancellation, and headless GUI startup auto-install tests.

## [0.1.0] - 2026-12-09

### Added
- **6-Crate Rust Workspace**: Structured the application cleanly into `zusic-core`, `zusic-net`, `zusic-sources`, `zusic-download`, `zusic-app`, and `zusic-gui`.
- **8 Built-in Music Sources**: Implemented NetEase Cloud Music, QQ Music, Kugou Music, Kuwo Music, Migu Music, Qianqian Music, Bilibili, and Ximalaya adapters, plus 6 playlist parsers, Ximalaya episode parsing, pure-Rust platform crypto helpers, and extensible `SourceRegistry`.
- **Trait-Isolated Network Layer**: Added `HttpTransport` trait with pure-Rust `ReqwestTransport` (`rustls-tls` + `ring`) as default and optional `wreq` TLS impersonation isolated behind the `tls-impersonate` feature flag.
- **Concurrent Download & Tagging Engine**: Implemented async `DownloadManager` (dynamic concurrency, atomic `.part` writes, throttled progress events), `HlsDownloader` (`m3u8-rs` + `CREATE_NO_WINDOW` `ffmpeg` transmuxing with graceful fallback), and `TagWriter` (`lofty` metadata/artwork embedding, pure-Rust ASF WMA fallback, `.lrc` sidecar export, and `.bak` rollback).
- **Pure Native Windows GUI (`Zusic.exe`)**: Built single-file `egui` / `eframe` (`glow`) desktop UI (`IMAGE_SUBSYSTEM_WINDOWS_GUI`, no console window) with Search, Playlist Parser, Downloads, and Settings tabs, cover preview with LRU cache, CJK/symbol fonts, log drawer, modal dialogs, embedded `.ico` & `VERSIONINFO`, `AppUserModelID` (`Zusic.Desktop`), and CLI flags (`--help`, `--config`, `--log-dir`, `--withdraw`).
- **Verification**: Added deterministic golden test fixtures and 89 automated workspace tests covering core models, networking, sources, downloads, service orchestration, and GUI acceptance.
