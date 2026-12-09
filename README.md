# Zusic

A native Windows desktop multi-source music search and download application written in Rust.

## Overview

Zusic provides a fast, lightweight native desktop interface built with `eframe` / `egui` on top of an asynchronous multi-crate Rust architecture. It supports searching tracks, parsing playlists/albums/episodes, managing concurrent downloads, and writing audio metadata tags.

## Features

- **Multi-Source Support**: Built-in adapters for NetEase Cloud Music, QQ Music, Kugou Music, Kuwo Music, Migu Music, Qianqian Music, Bilibili, and Ximalaya, backed by an extensible `SourceAdapter` registry.
- **Concurrent Download Pipeline**: Async download manager with progress events, HLS (`m3u8`) segment assembly, fallback handling, and embedded metadata/artwork tagging via `lofty`.
- **Native Desktop GUI**: Clean `egui` interface with Search, Playlist, Downloads, and Settings tabs, Windows AppUserModelID integration, and embedded application icon & version info.
- **CLI Support**: Supports `--config <PATH>`, `--log-dir <PATH>`, and `--withdraw` flags for custom runtime paths and automated smoke checks.

## Workspace Architecture

Zusic is organized as a 6-crate Cargo workspace under `crates/`:

| Crate | Responsibility |
| :--- | :--- |
| `zusic-core` | Core domain models, configuration loading/saving, event types, error definitions, and structured logging |
| `zusic-net` | Async HTTP client (`reqwest` + `rustls`), transport options, cookie management, host routing, and audio probing |
| `zusic-sources` | Music platform adapters, protocol crypto helpers, and dynamic `SourceAdapter` registry |
| `zusic-download` | Concurrent download manager, HLS stream downloader, ASF fallback, and audio tag writer |
| `zusic-app` | Application service (`ZusicAppService`) bridging UI requests, source queries, and download orchestration |
| `zusic-gui` | Native Windows GUI binary (`Zusic.exe`) powered by `eframe` / `egui` and `winres` |

## Prerequisites

- **Rust Toolchain**: `rustc` / `cargo` (edition 2021; `stable-x86_64-pc-windows-gnu` or MSVC on Windows).
- **Windows GNU Build Tools** (when using `x86_64-pc-windows-gnu`): MinGW-W64 `gcc` and `windres.exe` on `PATH`.

> **Note for Windows GNU (`x86_64-pc-windows-gnu`) users**: If you clone or place this repository inside a directory path containing non-ASCII characters, MinGW `ld.exe` may fail when reading `@linker-arguments` under CP936. Set `CARGO_TARGET_DIR` to an ASCII-only path before building or testing:
>
> ```powershell
> $env:CARGO_TARGET_DIR = "C:\cargo-target\zusic"
> ```
>
> (Alternatively, configure `target-dir` in a local, gitignored `.cargo/config.toml`.)

## Build & Test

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

## License

This project is licensed under the [MIT License](LICENSE).
