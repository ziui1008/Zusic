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

A lightweight, 100% pure native Windows desktop multi-source music search, streaming player, and lossless downloader written in Rust (`egui` / `eframe` + `rodio`).

## Download & Quick Start

1. Go to [GitHub Releases](https://github.com/ziui1008/Zusic/releases/latest).
2. Download either the standalone portable executable `Zusic-vX.Y.Z-windows-x86_64.exe` or the archive `Zusic-vX.Y.Z-windows-x86_64.zip`.
3. Optionally verify the file checksum against `SHA256SUMS.txt`.
4. Double-click `Zusic.exe` to run directly — single-file portable execution with **no installer**, **no console window**, and **no WebView2 / Electron / local web server**.

> **Fail-Closed Environment & FFmpeg Auto-Setup**: On startup, Zusic inspects local runtime directories and checks `ffmpeg.exe` availability (for lossless HLS `.m3u8` transmuxing). If missing, it opens a native Simplified Chinese **运行环境与依赖检测** modal and installs `ffmpeg.exe` into `%LOCALAPPDATA%\zusic\bin\ffmpeg.exe` exclusively from SHA-256 pinned mirrors (`npmmirror` `b6.0` primary, official pinned `b6.0` fallback, with TLS verification strictly enforced). If offline or cancelled, Zusic gracefully falls back to native segment assembly with corrected stream file extensions.
>
> **Fail-Closed In-App Updates**: Settings includes a GitHub Latest Release checker that strictly verifies `SHA256SUMS.txt` before staging any self-replacing upgrade.

## Supported Platforms

By default, Zusic runs fast two-stage concurrent search across **NetEase Cloud**, **QQ Music**, and **Kuwo Music**, and lets you toggle all 8 built-in sources or add custom declarative resolvers anytime:

| Platform | Adapter ID | Search / Preview / Download | Playlist / Episodes | Official Charts & Live Suggest |
| :--- | :--- | :---: | :---: | :---: |
| NetEase Cloud Music | `NeteaseMusicClient` | Yes | Playlist | Yes |
| QQ Music | `QQMusicClient` | Yes | Playlist | Yes |
| Kuwo Music | `KuwoMusicClient` | Yes | Playlist | Yes |
| Kugou Music | `KugouMusicClient` | Yes | Playlist | — |
| Migu Music | `MiguMusicClient` | Yes | Playlist | — |
| Qianqian Music | `QianqianMusicClient` | Yes | Playlist | — |
| Bilibili | `BilibiliMusicClient` | Yes | — | — |
| Ximalaya | `XimalayaMusicClient` | Yes | Episodes | — |

## Features

- **100% Pure Native Modern 3-Panel GUI & `0 Hz` Settled Motion**: Built with `eframe` / `egui` (`glow`), featuring 5 primary views (Search, Discover Charts, Playlist Parser, Downloads Manager, Settings) plus a sidebar Local Playlists section, Light/Dark themes with 5 accent palettes, 37 custom painter vector icons, cover-dominant-color ambient backdrop, and a damped motion engine that settles strictly to `0 Hz` idle repaint.
- **Two-Stage Fast Lazy Search, Smart Ranking & Content Discovery**: All 8 adapters support `metadata_only` lazy search with streaming arrival and on-demand URL resolution; multi-factor Smart Ranking prioritizes original studio tracks over covers/30s VIP clips; includes 260ms debounced 3-source live search suggestions, search history pills, and 9 official Soaring/Hot/New charts across NetEase, QQ, and Kuwo.
- **Built-in Pure-Rust Audio Player, Bilingual Lyrics & Native Desktop Floating Lyrics**: Powered by `rodio` + `symphonia` (MP3, FLAC, AAC/M4A/MP4, OGG/Vorbis, WAV) with zero-RAM local file streaming, bounded 512 MB LRU preview disk cache, lock-free 16-band Goertzel spectrum visualizer, synced bilingual lyrics (`译` toggle + manual-scroll pause), native transparent always-on-top desktop floating lyrics (click-through lock, color presets, opacity, dual/single-line persistence), silent cross-source playback fallback, and audio output device hot switching.
- **Resident Windows Desktop Shell**: Native Win32 system tray (`close_to_tray` background playback, dynamic Simplified Chinese context menu, `TaskbarCreated` Explorer-restart recovery), Windows SMTC integration (`souvlaki` lock-screen/volume flyout artwork & hardware media keys), global media hotkeys (`Ctrl+Alt+Space/Left/Right/L/S`), and sanitized `%APPDATA%\zusic\session.json` queue & position resume.
- **Local Playlists & Multi-Format Interchange**: Sanitized persistent Favorites and custom local playlists with one-click saving from online playlists, Play Next, Cross-Source Swap, and bidirectional **JSON / UTF-8 M3U(M3U8) / LX Music `.lxmc` (plain & zlib)** import/export.
- **Concurrent Resumable Download & Tagging Pipeline**: Dynamic `Semaphore` concurrency, per-download Quality Selection Modal (`LosslessFirst` / `High320k` / `Standard`), Pause/Resume HTTP `Range` + `If-Range` recovery, customizable filename templates (`{title}`/`{artist}`/`{album}`/`{source}`/`{id}` + `/` subdirectories) & conflict policies (`Rename` / `Skip` / `Overwrite`), HLS `.m3u8` downloader with AES-CBC decryption, `lofty` metadata/cover tagging (automatic MP4 WebP→PNG transcoding + pure-Rust ASF fallback), and sanitized download history.
- **Declarative Custom Resolvers, Health Diagnostics & Privacy Isolation**: Define and test JSON-template custom resolvers directly in Settings alongside a live `EndpointHealthTracker` latency/success-rate/circuit-breaker panel; built on pure-Rust `rustls` + `ring` with strict cookie isolation and sanitized persistence (zero signed URLs or credentials written to disk).
- **CLI Support**: Supports `--help`, `--version`, `--config <PATH>`, `--log-dir <PATH>`, and `--withdraw` for custom runtime paths and automated smoke checks.

## Workspace Architecture

Zusic is organized as a strict unidirectional 6-crate Cargo workspace under `crates/`:

| Crate | Responsibility |
| :--- | :--- |
| `zusic-core` | Domain models (`AppConfig`, `SongInfo`, `PlaybackSnapshot`), bilingual `lrc` parser, sanitized stores (`history`, `playlists` JSON/M3U/`.lxmc`, `session`), 4-layer config override merge, `EventBus`, and rotating logging |
| `zusic-net` | `HttpTransport` trait, pure-Rust `ReqwestTransport` (`rustls` + `ring`), partitioned cookie isolation, RAII `EndpointHealthTracker` with live latency/rate metrics, and `AudioProbe` |
| `zusic-sources` | Platform crypto & QQ QIMEI disk cache, 8 built-in adapters (lazy search + quality tiers), 6 playlist/episode parsers, official charts & live search suggestions (`discover`), and declarative `custom_resolver` |
| `zusic-download` | Async resumable `DownloadManager` (naming templates & conflict policies), `HlsDownloader`, Fail-Closed FFmpeg `EnvManager` (`CREATE_NO_WINDOW`), and `TagWriter` (`lofty` + WebP→PNG + ASF fallback) |
| `zusic-app` | Headless `ZusicAppService` facade, pure-Rust `AudioPlayer` (streaming playback, 16-band Goertzel spectrum, output device switching), LRU `PreviewAudioCache`, silent cross-source fallback, and Fail-Closed `updater` |
| `zusic-gui` | Pure native Windows GUI binary (`Zusic.exe`) powered by `eframe` / `egui`, `desktop_shell` (Win32 tray / `souvlaki` SMTC / global hotkeys), `desktop_lyrics`, damped motion engine, and 5 primary tabs |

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

Run formatting, zero-warning Clippy checks, and the full workspace test suite:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
```

Build the release Windows GUI binary (`Zusic.exe`):

```powershell
cargo build --release -p zusic-gui
```

Inspect version and CLI flags:

```powershell
.\target\release\Zusic.exe --version
.\target\release\Zusic.exe --help
```

Supported CLI options:

- `--help` / `-h` — Print CLI help and exit
- `--version` / `-V` — Print version and exit
- `--config <PATH>` — Use a custom `config.json` path
- `--log-dir <PATH>` — Write runtime logs to a custom directory
- `--withdraw` — Initialize and exit cleanly for smoke verification

## Changelog

See [CHANGELOG.md](CHANGELOG.md) for version history and release notes.

## Disclaimer

This project is intended strictly for personal learning, technical research, and software engineering practice. Please respect music copyrights and comply with the Terms of Service of all target platforms.

## License

This project is licensed under the [MIT License](LICENSE).
