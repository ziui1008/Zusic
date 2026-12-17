# Changelog

All notable changes to **Zusic** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.8.1] - 2026-12-18

### Fixed
- **Discover Charts Tab Virtual Row Layout & Column Alignment (`zusic-gui`)**: Replaced the unbounded `Frame::show` + `ui.horizontal_centered` row wrapper inside `ScrollArea::show_rows` (which expanded Row 01 to fill the entire scroll viewport and pushed subsequent chart tracks off-screen) with exact `44px` `allocate_exact_size` rows and zero-gap `fixed_column_cell` columns across all 6 columns (`#`, `歌曲`, `歌手`, `专辑`, `时长`, `操作`); moved row click allocation ahead of child buttons so action buttons are never shadowed, added row hover highlight and static paused EQ indicator, keyed scroll state on `(source, chart_kind)` to reset to rank `01` when switching charts, cleared stale tracks on uncached chart switches (with instant same-frame cache hits), and added a headless `egui` multi-row geometry & `0 Hz` idle regression test.

## [0.8.0] - 2026-12-14

### Added
- **Discover / Official Charts Tab & Live Search Suggestions (`zusic-sources`, `zusic-app`, `zusic-gui`)**: Added official Soaring / Hot / New Songs charts across NetEase Cloud, QQ Music, and Kuwo Music (`discover.rs`, `discover_tab.rs`, 5-minute TTL cache) with one-click play-all and save-to-local-playlist; added 260ms debounced multi-source live search suggestions popover under the top search bar.
- **Bilingual Lyrics & Desktop Floating Lyrics Customization (`zusic-core`, `zusic-sources`, `zusic-app`, `zusic-gui`)**: Extended `LrcLine` with `translation: Option<String>` and `parse_bilingual_lrc` (aligned dual-track and merged bilingual LRC auto-folding); extracted translated lyrics from NetEase (`tlyric.lyric`) and QQ (`trans`) and cached them in `PreviewAudioCache`; added one-click bilingual toggle (`译`) in both immersive lyrics stage and desktop floating lyrics plus color presets, opacity stepping, and dual/single-line mode persisted in `session.json`.
- **Playlist Ecosystem Interchange & Custom Download Naming / Conflict Policies (`zusic-core`, `zusic-download`, `zusic-app`, `zusic-gui`)**: Added JSON, UTF-8 M3U/M3U8, and LX Music `.lxmc` (plain JSON + zlib/deflate/gzip) bidirectional playlist import/export, one-click save-as-local-playlist for parsed online playlists, customizable download filename templates (`{title}`, `{artist}`, `{album}`, `{source}`, `{id}`, subdirectory `/`) and `FilenameConflictPolicy` (`Rename` / `Skip` / `Overwrite`).
- **Declarative Custom Resolvers & Live Endpoint Health Panel (`zusic-net`, `zusic-sources`, `zusic-app`, `zusic-gui`)**: Upgraded `EndpointHealthTracker` with per-endpoint request/success/failure counts, average/latest latency, and single-endpoint reset; added declarative JSON-template custom audio resolvers (`custom_resolver.rs`) with live Settings management, one-click testing, and real-time circuit-breaker health diagnostics.
- **Fail-Closed In-App Update Checker (`zusic-app`, `zusic-gui`)**: Added GitHub Latest Release checker (`updater.rs`) enforcing mandatory `SHA256SUMS.txt` verification before staging a self-replacing Windows upgrade (rejecting missing checksums or hash mismatches and cleaning up temporary files immediately).
- **Audio Output Device Selection & QQ QIMEI Disk Persistence (`zusic-sources`, `zusic-app`, `zusic-gui`)**: Added system output device enumeration and hot switching via `rodio::cpal` (with automatic fallback to default device), plus 7-day TTL atomic disk caching for QQ QIMEI (`%LOCALAPPDATA%\zusic\cache\qq_qimei.json`).

### Fixed
- **HLS Fallback Extension & MP4 WebP Cover Transcoding (`zusic-download`)**: Corrected HLS fallback output extension when FFmpeg remux is unavailable/failed so `.m3u8` tasks save with the actual merged stream extension (e.g. `.ts`/`.aac`); automatically transcoded WebP/GIF covers to PNG before writing MP4 `covr` atoms.

## [0.7.0] - 2026-12-14

### Added
- **Windows System Tray & Background Playback Loop (`zusic-gui`)**: Added native Win32 system tray integration (`Shell_NotifyIconW`, dynamic Simplified Chinese context menu, `TaskbarCreated` Explorer-restart recovery, and `close_to_tray` close-interception) on a dedicated 0%-idle-CPU `GetMessageW` thread (`desktop_shell.rs`). Minimizing to tray keeps playback, natural EOF auto-advance, and error auto-skip running seamlessly in the background and restores the main window immediately on click or media raise.
- **Windows SMTC & Global Media Hotkeys (`zusic-gui`)**: Integrated `souvlaki` v0.8 for Windows System Media Transport Controls (lock screen / volume flyout artwork, title/artist/album, progress sync, hardware & Bluetooth headphone media keys) alongside Win32 `RegisterHotKey` global shortcuts (`Ctrl+Alt+Space`, `Ctrl+Alt+Left/Right`, `Ctrl+Alt+L`, `Ctrl+Alt+S`) with live Settings toggles.
- **Sanitized Playback Session Persistence & Resume (`zusic-core`, `zusic-app`, `zusic-gui`)**: Added atomic `%APPDATA%\zusic\session.json` persistence (`session.rs`) saving up to 500 sanitized queue entries (zero signed URLs, `raw_data`, or cookies), current index, playback position, volume/mute, play mode, lyrics offset/font size, and Desktop Floating Lyrics geometry/lock state; restores silently to `Idle` on startup and resumes from the saved position via `AudioPlayer::play_bytes_from` / `play_file_from` on Play/Space.
- **Bounded LRU Preview Audio Disk Cache (`zusic-app`, `zusic-gui`)**: Added SHA-256 keyed `%LOCALAPPDATA%\zusic\cache\preview` LRU cache (`preview_cache.rs`, default `512 MB`, configurable `0..=4096 MB` with live usage stats & one-click clear in Settings) for zero-HTTP, zero-RAM streaming replay with cached cleaned LRC lyrics.
- **Silent Cross-Source Fallback & Auto-Skip Circuit Breaker (`zusic-app`, `zusic-gui`)**: Added `fallback_match.rs` ranking and concurrent `metadata_only` cross-source fallback (`3.5s` timeout, Top 2 candidates) when preview playback fails on the primary source (with non-blocking status notice), plus consecutive-failure auto-skip with automatic circuit breaking.

## [0.6.2] - 2026-12-13

### Performance
- **Two-Stage Lazy Search (`zusic-core`, `zusic-sources`, `zusic-app`, `zusic-gui`)**: Added backward-compatible `metadata_only` search mode across all 8 built-in adapters (`NetEase`, `QQ`, `Kuwo`, `Kugou`, `Migu`, `Qianqian`, `Bilibili`, `Ximalaya`) and enabled it for GUI searches (`trigger_search`), returning track metadata, covers, durations, and format hints in a single search request per source while resolving audio stream URLs lazily on preview or download. Live 3-source concurrent search latency drops from `~4.01s` to **`~0.71s`** (Kuwo `215ms`, NetEase `314ms`, QQ `701ms` with zero errors).
- **Zero-Allocation Table Visibility & Smart Ranking Cache (`zusic-gui`)**: Added `songs_fingerprint` digest caching to `SearchTab::visible_indices` and `PlaylistTab::visible_indices` so 30 FPS playback/spectrum frames skip redundant smart-ranking and sorting work whenever tracks, filters, and sort state are unchanged.

### Added
- **Complete 8-Source On-Demand `resolve_playable` + `QualityPreference` (`zusic-sources`, `zusic-app`, `zusic-gui`)**: Implemented `SourceAdapter::resolve_playable` and quality-tier selection for the remaining 4 sources — **Migu** (`PQ` priority & no 128→320 rewrite on `Standard`), **Qianqian** (`3000`/`320`/`128`/`64` tier ordering), **Bilibili** (`bvid`→`cid` lookup + DASH bandwidth tier selection), and **Ximalaya** (`MP3_64` priority on `Standard`) — using `merge_resolved_playable`; wired lazy resolution into episode downloads and emitted explicit `DownloadStateChanged(TaskStatus::Failed)` notifications if on-demand download resolution fails without a fallback URL.

### Changed
- **Dependency & Stub Cleanup (`Cargo.toml`, `zusic-net`, `zusic-gui`)**: Replaced `egui_extras::TableBuilder` in `EpisodePickerDialog` with native `egui::ScrollArea::show_rows` + `fixed_column_cell` and removed `egui_extras`; removed the unused `WreqImpersonateTransport` placeholder stub, `tls-impersonate` feature, and disabled `curl_cffi` checkboxes in Settings while preserving legacy `config.json` deserialization compatibility (`Cargo.lock` reduced by 223 lines).

## [0.6.1] - 2026-12-13

### Fixed
- **Exact Fixed-Width Table Column Alignment & Dirty Album Cleanup (`zusic-gui`)**: Replaced shrinking `allocate_ui_with_layout` cells with clipped `fixed_column_cell` slots across Search, Playlist, and Local Playlist tables so `#` / `歌曲` / `歌手` / `专辑` / `时长` headers and rows align vertically with pixel accuracy, and sanitized placeholder album strings (`"NULL"`, `"none"`, `"N/A"`) to `"—"`.
- **Smart Ranking Cross-Source Original-Artist Calibration (`zusic-gui`)**: Balanced platform-native popularity scoring (capping NetEase `pop` at `8.0` and adding Kuwo MV signals) so viral covers on one platform cannot outrank lossless studio originals on another; recognized cover markers like `(原唱 XXX)`, `(女声版)`, `(深情版)` for downranking while boosting the referenced original artist and distinct studio albums.

## [0.6.0] - 2026-12-13

### Added
- **Smart Default Ranking for Search Results (`zusic-gui`)**: Added a multi-factor Smart Ranking engine (`smart_rank_score` & `compute_smart_ranked_indices`) as the default sort order for search results, scoring keyword match precision (exact title, base title, multi-token title+artist, artist, prefix, album), studio-original boost vs. instrumental/DJ/cover/Live downranking (automatically skipped when explicitly queried), platform-native popularity & rank (`pop`, `SCORE100`, `HOT`, `mv`, per-source rank position), cross-source consensus across platforms, full-length vs. 30s VIP preview clip filtering, and stream/metadata quality. Added a one-click `智能排序` / `恢复智能排序` pill in the search toolbar.
- **LX Music–Inspired Features & Smooth Native Motion Engine (`zusic-core`, `zusic-app`, `zusic-gui`)**:
  - Added sanitized local playlist persistence (`%APPDATA%\zusic\playlists.json`) with built-in **我喜欢的音乐** (`favorites`), custom local playlists (create/rename/delete/filter/batch-download), and persistent **Search History** pills (`AppConfig::search_history`).
  - Added **Play Next (`下一首播放`)**, per-item queue removal, and **Cross-Source Swap Search (`跨源换源搜索`)** across Search, Playlist, and Local Playlist views.
  - Added a **Native Transparent Always-On-Top Desktop Floating Lyrics** viewport (`desktop_lyrics.rs`) supporting drag-to-move, hover transport & font-size controls, and mouse-passthrough lock mode (with unlock shortcut in the bottom bar).
  - Added a zero-idle-CPU (`0 Hz` settled) damped motion engine (`motion.rs`), real-time lock-free **16-band Goertzel audio spectrum** (`SpectrumTapSource`), dancing 3-bar active-track EQ indicators, cover-dominant-color ambient atmospheric glow backdrop, gliding sidebar selection pill, and smooth damped immersive lyrics scrolling with top/bottom gradient fade masks and manual-scroll pause/resume.
- **Per-Download Quality Modal (`zusic-app`, `zusic-gui`)**: Removed the persistent quality dropdown from the top bar and replaced it with a centered **Download Quality Selection Modal** (`无损优先 FLAC` / `高品质 320k` / `标准 128k`) opened whenever downloading tracks (single, batch, playlist, local playlist, player bar, or episodes), backed by concurrent on-demand quality resolution (`start_resolve_and_enqueue_downloads_with_quality`).

### Changed
- **Default Standard (128k) Online Preview & Default 3-Source Concurrent Search (`zusic-core`, `zusic-sources`, `zusic-app`, `zusic-gui`)**:
  - Decoupled online preview quality (`AppConfig::preview_quality`, defaulting to `QualityPreference::Standard` / 128 kbps) from download quality (`quality_preference`), wired `QualityPreference` through NetEase, QQ, Kugou, and Kuwo resolvers, and exposed both settings clearly in the Settings tab.
  - Changed `default_enabled_sources()` to the 3 core sources (**NetEase Cloud**, **QQ Music**, **Kuwo Music**) loaded concurrently via `JoinSet` with streaming per-source UI arrival, and added a one-click `默认三源` preset in the source picker.
- **Click-Outside Dismissal for Popovers & Modals (`zusic-gui`)**: Enabled instant click-outside dismissal (without requiring the `×` button) across the source selector popover, play queue drawer, download quality modal, and new local playlist dialog.

### Performance
- **Live-Benchmarked 3-Source Search & Preview Latency Optimization (`zusic-sources`)**:
  - Reordered third-party parse endpoints by live availability and RTT (`netease:bugpk` first, `kuwo:haitangw` first, `qq:vkeys` -> `qq:tang`), tightened third-party fast-fail options (`2.0s` connect / `3.5s` read / `0` in-place retries), added BugPk outer-placeholder early-stop and high-hit tier ordering, bounded per-track fallback chain budget (`2.6s`) so copyright-restricted tracks cannot stall search batches, overlapped QQ `vkeys` audio probe with lyric fetching via `tokio::join!`, added `quality=4` to QQ Standard/High320k tiers, and added a fresh-`searchid` re-signed retry on transient QQ empty responses.

## [0.5.1] - 2026-12-13

### Added
- **Streaming Local Audio Playback & WASAPI Recovery (`zusic-app`)**: Added `probe_audio_file` and `AudioPlayer::play_file` (`PlayerCommand::PlayFile`) to stream local audio files directly via `BufReader<File>` with zero full-file RAM buffering and no `80 MiB` cap for local lossless tracks; released `OutputStream` cleanly on `Stop` and natural EOF; added automatic WASAPI default-device recovery (`acquire_sink_with_recovery`), dead audio worker respawn (`ensure_worker_started`), and accurate seek/pause position broadcasts.

### Fixed
- **Preview Concurrency, Cancellable Media Reads & Runtime Safety (`zusic-app`)**: Added `preview_switch_lock` to prevent `Loading` state deadlocks during rapid track switching; wrapped chunked cover and preview audio reads in `tokio::select!` with `Vec::with_capacity` preallocation so cancelled previews abort promptly; guarded `run_on_service_runtime` against `RuntimeFlavor::CurrentThread` before spawning.
- **RAII Circuit-Breaker Permits & No-Hit Protection (`zusic-net`, `zusic-sources`)**: Added generation-stamped RAII `AttemptPermit` guards so cancelled/dropped half-open probe futures automatically release their probe slot; opened the circuit after 6 consecutive `NoHit` responses; prevented `bypass_circuit` from corrupting active half-open probes; cleared endpoint failure state on `record_success`.
- **4-Layer Header Precedence & Audio Probe Hardening (`zusic-core`, `zusic-net`)**: Implemented case-insensitive deduplication (`insert_header_ci`) inside `merge_request_overrides` across all 4 override layers, fixing ASCII-order precedence inversions (e.g. `"Referer"` vs `"referer"`); hardened `AudioProbe` to reject `text/*`, `image/*`, `application/json|xml`, and HTML/JSON error pages even on `.mp3` URLs, return `None` size on HTTP `206` with unknown `Content-Range: bytes .../*`, and prefer RFC 6266 `filename*=` in `Content-Disposition`.
- **Download Resume, HLS & Tagging Reliability (`zusic-download`)**: Updated `DownloadManager` to skip weak ETags (`W/"..."`) in `If-Range`, clear stale `resume_meta` on `200 OK` rewrites, retry transient `408`/`429`/`5xx` resume failures across stream retry attempts, and offload `on_completed` history callbacks via `tokio::task::spawn_blocking` before marking `TaskStatus::Completed`; added `kill_on_drop(true)`, `AES-192-CBC`/`AES-256-CBC`, and odd-length hex IV padding in `HlsDownloader`; shortened `TagWriter` temp paths (`.z<hash>.tmp.<ext>`) to avoid `MAX_PATH` overflows, added WebP/GIF/BMP MIME sniffing, and enforced cancellable `8 MiB` streaming cover downloads with `isolate_cookies: true`.
- **LRC Parsing, Windows Log Rotation & Reserved Filenames (`zusic-core`)**: Updated `lrc.rs` to strip UTF-8 BOM, handle `\r\n`/`\r`/`\n` and spaces between chained timestamps, preserve bracketed lyric markers (`[男]`, `[Chorus]`), and clamp offset adjustments; added a `thread_local!` re-entrancy guard in `RingBufferLayer`, closed the active `fs::File` handle before Windows log rotation `fs::rename` with a `30s` lock retry cooldown, and buffered log events atomically; escaped Windows reserved filenames with trailing spaces/dots before extensions and re-checked reserved names after path-length truncation.
- **Source Adapter Hardening (`zusic-sources`)**: Capped NetEase `manshuo` inline payloads at `16 MiB`, skipped redundant official lyric fetches when `chosen.lyric` is already present, kept lyric body read errors non-fatal, bounded playlist pagination loops (`total_count > 0.0` + 200-page ceiling), returned `None` instead of 404 QQ cover URLs when `album_mid` is empty, and stripped auth/cookie headers on cross-domain Qianqian `lyric_url` requests.

## [0.5.0] - 2026-12-13

### Added
- **Minimalist 3-Panel Modern UI/UX Overhaul (`zusic-core`, `zusic-app`, `zusic-gui`)**: Redesigned the desktop layout inspired by LX Music and Apple Music with a `184px` left navigation rail, a single-row pill search bar with compact source-picker popover (`音源 N/M ▾`), full-width borderless `44px` track rows with hover vector actions and floating batch download bar, a persistent `74px` unified bottom player bar (edge seek bar, `48px` cover art, playback queue drawer, ListLoop / SingleLoop / Shuffle modes, custom thin volume bar), and a `240px` cover + large-type immersive synced LRC lyrics stage.
- **26 Custom Painter Vector Icons & 5 Accent Themes (`zusic-core`, `zusic-gui`)**: Added pure `egui::Painter` anti-aliased vector icons (`icons.rs`) and persistent Light / Dark dual backdrops paired with 5 accent colors (`AccentColor::Ocean` soft blue default `#3B9EFF` / `#64B5FF`, `Emerald`, `Rose`, `Amber`, `Violet`).

### Fixed
- **Playback Auto-Advance on Natural Track Completion (`zusic-core`, `zusic-app`, `zusic-gui`)**: Added explicit `PlaybackSnapshot::ended_naturally` state set only on natural EOF (never on manual stop or error) and latched auto-advance inside `PlayerBar` so `ListLoop`, `SingleLoop`, and `Shuffle` reliably advance queues even when `AudioPlayer` resets `position_ms` to `0` and emits `PlaybackStateChanged` via `EventBus`.
- **On-Demand `resolve_playable` Metadata Preservation (`zusic-sources`)**: Fixed `build_resolve_meta` across NetEase, QQ, Kugou, and Kuwo adapters to read `raw_data["search"]` (with fallback to `"search_result"`) and populate QQ `"title"` so `resolve_playable` retains `AlbumID`, `MixSongID`, `albummid`, and track metadata during URL refresh.
- **Download Queue `Queued -> Pause -> Resume` Concurrency Race (`zusic-download`)**: Transitioned `Queued -> Downloading` atomically inside `DownloadManager::dispatch_loop` under lock and guarded `run_download_task` so duplicate queue entries can never spawn concurrent workers writing to the same `.part` file.
- **Atomic History & Config Persistence on Windows (`zusic-core`)**: Removed destructive `fs::remove_file(&target)` fallback in `DownloadHistoryStore::save` and added bounded sharing-violation retry loops in both `history.rs` and `config.rs` so existing files are never erased on transient Windows file locks.
- **GUI Virtualization, Controls & Theme Hygiene (`zusic-gui`)**: Added stable `push_id` / `.id_salt(...)` scopes to all 4 virtualized `show_rows` lists, resumed paused tracks cleanly on play/double-click instead of restarting from `00:00`, fixed `Esc` Z-order and IME/modal shortcut gating, applied Settings theme/accent updates immediately without waiting for the next input event (and removed the duplicate theme dropdown), and fixed cover cache failure retention and per-frame byte cloning while decoding.

### Security
- **Fail-Closed FFmpeg Installer & Enforced TLS Verification (`zusic-download`)**: Removed unverified `gh-proxy.com` and mutable `gyan.dev` fallback mirrors from `DEFAULT_FFMPEG_MIRRORS`, pinned SHA-256 verification across all built-in `b6.0` mirrors, refused unverified mirrors when `verify_exec = true`, and forced `verify: Some(true)` on FFmpeg binary downloads even when global `verify_tls` is disabled.
- **Strict Cookie Isolation, TLS Fallback Hardening & Kuwo Zlib Cap (`zusic-net`, `zusic-sources`)**: Prevented `request_overrides.cookies` and `Cookie`/`Authorization` headers from leaking through `isolate_cookies: true`, third-party request builders, and non-first-party audio probes; stripped URL tokens before `is_tls_error` matching; stripped credentials and blocked `Set-Cookie` persistence on `tls_fallback` retries; guarded `KuwoCryptoUtils::xor_encrypt` against empty keys and capped `decode_lyrics` zlib decompression at `2 MiB`.

## [0.4.0] - 2026-12-13

### Added
- **Built-in Pure-Rust Audio Preview Player & Synced LRC Lyrics (`zusic-core`, `zusic-app`, `zusic-gui`)**: Added a 100% pure-Rust preview player powered by `rodio` + `symphonia` (`MP3`, `FLAC`, `AAC/M4A/MP4`, `OGG/Vorbis`, `WAV`) on a lazily-spawned dedicated audio thread with `0%` idle CPU usage, a floating Liquid Glass mini player bar (play/pause, stop, draggable seek bar, volume/mute, single-line live lyric ticker), an expandable synchronized LRC window + Search inspector live lyric highlight with auto-scroll-to-center and click-to-seek, local-file-first offline preview, and automatic expired-URL refresh via `SourceAdapter::resolve_playable`.
- **Light Frost & Dark Obsidian Liquid Glass Theme (`zusic-core`, `zusic-app`, `zusic-gui`)**: Added persistent `ThemeMode` (`Light` / `Dark`) with a high-contrast Obsidian Liquid Glass dark palette (`#0B1018` ambient backdrop, frosted dark glass cards/toolbars/modals, crisp ice-blue accents), one-click top-bar toggle, and Settings sync while strictly preserving `0 Hz` idle repaint.
- **Pause/Resume Downloads with HTTP `Range` Resume & Sanitized History (`zusic-core`, `zusic-download`, `zusic-app`, `zusic-gui`)**: Added `TaskStatus::Paused`, pause/resume/pause-all controls, `.part` preservation on pause/retry with HTTP `Range` + `If-Range` (`206` append / `200` safe rewrite / `416` handling), atomic sanitized `%APPDATA%\zusic\history.json` persistence (excluding raw payloads, signed URLs, and cookies), and instant `[已下载]` badges across Search and Playlist tables.
- **Audio Quality Preference & On-Demand URL Resolution (`zusic-core`, `zusic-sources`, `zusic-app`, `zusic-gui`)**: Added `QualityPreference` (`LosslessFirst` / `High320k` / `Standard`) selector in the top bar and Settings, plus `SourceAdapter::resolve_playable` across NetEase, QQ, Kugou, and Kuwo adapters.
- **Desktop Power-User UX (`zusic-gui`)**: Added clickable column sorting (Asc / Desc / Default) and live keyword filtering across Search and Playlist tables without breaking selection indices, right-click context menus across Search, Playlist, and Downloads tables, non-intrusive global shortcuts (`Ctrl+F`, `Ctrl+A`, `Space`, `Esc`), and zero-polling paste/input playlist URL detection with one-click jump to Playlist parsing.

### Changed
- **Search Pipeline Performance (`zusic-net`, `zusic-sources`)**: Added 300s instance-scoped TTL bootstrap caching (`qqovo`, `xiaoqin`, `znnu`, `jbsou`), consolidated `ensure_song_meta` to once per track with a sentinel guard, and enabled early-stop concurrent search parsing once strict page targets are met.

### Security
- **Removed Legacy Hardcoded NetEase `MUSIC_U` Cookie (`zusic-sources`)**: Cleared `DEFAULT_COOKIES` in `crypto_netease.rs` so anonymous visitor mode embeds zero account session credentials while preserving user-configured cookie overrides and third-party fallback routing.

## [0.3.2] - 2026-12-13

### Fixed
- **Environment Detection Separation (`zusic-app`)**: Decoupled `env_search_exe_dir` from `env_search_system_path` in `ZusicAppServiceBuilder` / `ZusicAppService` so disabling system `PATH` lookup no longer disables portable FFmpeg discovery beside `Zusic.exe`.
- **Cover Fetch Concurrency, Single-Flight & Size Guard (`zusic-app`)**: Bounded concurrent cover fetches via a 4-permit semaphore, deduplicated concurrent requests for the same cover URL with single-flight fan-out to all waiting track identifiers, and enforced an `8 MiB` response-size cap to prevent oversized payloads from exhausting memory.
- **Runtime Re-entrancy Guard (`zusic-app`)**: Protected `ZusicAppService::run_on_service_runtime` against Tokio worker starvation/deadlock via `Handle::try_current()` (`block_in_place` on multi-thread runtimes, explicit error on current-thread runtimes).
- **Async Off-Thread Cover Decoding (`zusic-gui`)**: Moved `image::load_from_memory` and `180x180` thumbnail scaling off the `egui` UI thread onto a bounded background decode channel while preserving corrupt-payload cache eviction and `0 Hz` idle repaint gating.
- **Non-Blocking Folder Picker & Disabled Placeholder TLS Toggles (`zusic-gui`)**: Moved `rfd::FileDialog::pick_folder()` off the UI thread so the main window stays responsive while choosing an output directory, and disabled the unimplemented `curl_cffi` placeholder checkboxes with clear Simplified Chinese tooltips while preserving `config.json` compatibility.
- **CI & Release Pipeline Hardening**: Added `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `--version` parity smoke checks to CI/Release workflows; enforced release tag parity with `Cargo.toml` and generated Release notes dynamically from `CHANGELOG.md`.

## [0.3.1] - 2026-12-13

### Fixed
- **Security & Cookie Isolation**: Added `HttpRequestOptions::isolate_cookies` and host-scoped session `cookie_jars` so platform/VIP cookies are never sent to third-party APIs or foreign audio probe CDNs.
- **FFmpeg Auto-Installer Hardening**: Disabled `tls_fallback` on FFmpeg binary downloads, added pinned SHA-256 verification for `npmmirror` `b6.0`, Content-Length EOF truncation detection, real write-probe checks for directories, bounded 5s `-version` probing on a staging binary before atomic swap with `.bak` rollback, corrupted-binary auto-repair detection, and a single-flight install guard.
- **Source Decompression & Quality Downgrade Fixes**: Removed manual `Accept-Encoding` headers breaking `reqwest` decompression in `Qianqian` and `Bilibili`; fixed `else { break; }` / `Err(_) => break` aborts across quality-downgrade loops in `Kugou`, `QQ`, `Kuwo`, `Netease`, `Migu`, and `Qianqian`; guarded `is_below_320kbps` against zero-byte chunked CDNs; fixed `AudioProbe` `206 Content-Range` sizing and `Range: bytes=0-8191` GET fallback; fixed `Kugou` `timeLength`/`AlbumID`/`dfid`, `Migu` MB/KB size parsing & 128k fallback, `Netease` `xiaoqin` level check, and `EndpointHealthTracker` probe-failure accounting.
- **Instrumental & Playlist Duration Fix (`00:00:05` Bug)**: Fixed `Netease` (`bugpk`/`znnu`) and `QQ` (`xcvts`) third-party parsers overwriting authoritative track durations (`dt`/`interval`) with LRC timestamps (which turned instrumental tracks containing `[00:05.00]纯音乐，请欣赏` into `00:00:05`); hardened `extract_duration_seconds_from_lrc` to ignore pure-music notices, credit-only lines, and `[99:xx.xx]` sentinels; added batch `/api/v3/song/detail` metadata enrichment in `NeteaseAdapter::parse_playlist` so unauthenticated playlists beyond the first 20 tracks retain exact durations.
- **Download, HLS & Single-Pass Tagging**: Consolidated `TagWriter::write_tags_and_assets` into a single `safe_edit_audio` pass (3x fewer full-file copies), fixed `ID3v2.3` `APIC` UTF-16 encoding and ASF bitrate overflow, propagated `tools_dir` into `HlsDownloader`, honored cancellation during `Tagging`, fixed `ConcurrencyController::resize` partial drain, verified HTTP `206`/truncated downloads, and stripped `downloaded_contents` from `EventBus` snapshots.
- **Liquid Glass GUI & Frame Performance**: Intersected `glass_progress_bar_colored` clip rects with parent `ScrollArea` clip rects; fixed global Cookie save and top-bar source persistence; fixed `"环境：安装中..."` click re-entry; added table column `.clip(true)`/`.truncate()`, `Ctrl` multi-select in Downloads, properly quoted `explorer.exe /select,"<path>"`, zero-copy read-only `TextEdit` fields, fixed modal window IDs, virtualized log drawer rows, O(1) Chinese source display lookup, zero per-frame cover byte cloning, and localized remaining validation strings.
- **Engineering & Binary Hygiene**: Cleared all 52 `cargo clippy --workspace --all-targets` warnings (boxed large `AppEvent`/`PlaylistTabAction` variants, removed unused `tracing-appender` & `egui_extras/image`), added 10 MiB log file rotation and atomic config backups, and enabled `lto = "fat"` + `codegen-units = 1` + `panic = "abort"` release optimization.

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
