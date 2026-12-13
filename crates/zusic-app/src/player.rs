//! Pure-Rust audio preview player backed by `rodio` + `symphonia`.
//!
//! Owns a lazily-spawned dedicated audio thread so WASAPI `OutputStream` stays thread-affine
//! and consumes 0% CPU whenever playback is Idle, Paused, or Error.

use std::fs::File;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rodio::{Decoder, OutputStream, Sink, Source};
use zusic_core::{
    now_epoch_seconds, AppEvent, EventBus, PlaybackSnapshot, PlaybackStatus, SongInfo,
};

const PLAYING_POLL_INTERVAL: Duration = Duration::from_millis(120);

/// Validate audio bytes using the pure-Rust `rodio`/`symphonia` decoder and probe duration.
pub fn probe_audio_bytes(bytes: &[u8]) -> Result<Option<u64>, String> {
    if bytes.is_empty() {
        return Err("音频数据为空".to_string());
    }
    let decoder = Decoder::new(Cursor::new(bytes.to_vec()))
        .map_err(|err| format!("不支持或损坏的音频格式: {err}"))?;
    Ok(decoder.total_duration().map(|d| d.as_millis() as u64))
}

/// Validate a local audio file via streaming `BufReader<File>` without loading the file into RAM.
pub fn probe_audio_file(path: &Path) -> Result<Option<u64>, String> {
    let file = File::open(path).map_err(|err| format!("无法打开本地音频文件: {err}"))?;
    let meta = file
        .metadata()
        .map_err(|err| format!("无法读取本地音频文件信息: {err}"))?;
    if meta.len() == 0 {
        return Err("本地音频文件为空".to_string());
    }
    let decoder = Decoder::new(BufReader::new(file))
        .map_err(|err| format!("不支持或损坏的本地音频格式: {err}"))?;
    Ok(decoder.total_duration().map(|d| d.as_millis() as u64))
}

enum PlayerCommand {
    Play {
        generation: u64,
        song: Box<SongInfo>,
        bytes: Vec<u8>,
        fallback_duration_ms: Option<u64>,
    },
    PlayFile {
        generation: u64,
        song: Box<SongInfo>,
        path: PathBuf,
        fallback_duration_ms: Option<u64>,
    },
    Pause,
    Resume,
    Stop,
    Seek {
        position_ms: u64,
    },
    SetVolume {
        volume: f32,
        muted: bool,
    },
    Shutdown,
}

#[derive(Debug)]
struct MockClockState {
    started_at: Option<Instant>,
    accumulated_ms: u64,
    duration_ms: u64,
}

struct SharedState {
    snapshot: PlaybackSnapshot,
    generation: u64,
    mock_clock: Option<MockClockState>,
}

struct WorkerSlot {
    tx: Sender<PlayerCommand>,
    handle: Option<JoinHandle<()>>,
}

/// Thread-safe pure-Rust audio preview controller.
pub struct AudioPlayer {
    event_bus: Arc<EventBus>,
    shared: Arc<Mutex<SharedState>>,
    worker: Mutex<Option<WorkerSlot>>,
    mock_mode: bool,
}

impl AudioPlayer {
    /// Create a real audio player using `rodio` + `symphonia` (lazily spawns the audio thread).
    pub fn new(event_bus: Arc<EventBus>) -> Self {
        Self {
            event_bus,
            shared: Arc::new(Mutex::new(SharedState {
                snapshot: PlaybackSnapshot::default(),
                generation: 0,
                mock_clock: None,
            })),
            worker: Mutex::new(None),
            mock_mode: false,
        }
    }

    /// Create a headless/mock-output audio player for deterministic CI & unit tests.
    ///
    /// Still runs the real `rodio`/`symphonia` decoder on submitted audio bytes to verify decoding,
    /// without opening a physical audio output device.
    pub fn new_mock(event_bus: Arc<EventBus>) -> Self {
        Self {
            event_bus,
            shared: Arc::new(Mutex::new(SharedState {
                snapshot: PlaybackSnapshot::default(),
                generation: 0,
                mock_clock: None,
            })),
            worker: Mutex::new(None),
            mock_mode: true,
        }
    }

    /// Current playback snapshot. Refreshes mock playback clock when in mock mode.
    pub fn snapshot(&self) -> PlaybackSnapshot {
        let mut emit_ended: Option<PlaybackSnapshot> = None;
        let snap = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if self.mock_mode && guard.snapshot.status == PlaybackStatus::Playing {
                let elapsed_state = guard.mock_clock.as_ref().map(|mc| {
                    let delta = mc
                        .started_at
                        .map(|t| t.elapsed().as_millis() as u64)
                        .unwrap_or(0);
                    (mc.accumulated_ms.saturating_add(delta), mc.duration_ms)
                });
                if let Some((pos, dur)) = elapsed_state {
                    if dur > 0 && pos >= dur {
                        guard.snapshot.status = PlaybackStatus::Idle;
                        guard.snapshot.position_ms = 0;
                        guard.snapshot.can_seek = false;
                        guard.snapshot.ended_naturally = true;
                        if let Some(mc) = guard.mock_clock.as_mut() {
                            mc.started_at = None;
                            mc.accumulated_ms = 0;
                        }
                        emit_ended = Some(guard.snapshot.clone());
                    } else {
                        guard.snapshot.position_ms = pos;
                    }
                }
            }
            guard.snapshot.clone()
        };
        if let Some(ended) = emit_ended {
            publish_snapshot(&self.event_bus, ended);
        }
        snap
    }

    /// Advance the player generation and mark state as `Loading` for `song`.
    /// Returns the new generation token so stale async fetches can be ignored.
    pub fn begin_loading(&self, song: SongInfo) -> u64 {
        let (generation, snap) = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.generation = guard.generation.saturating_add(1);
            let generation = guard.generation;
            let duration_ms = song.duration_s.filter(|&d| d > 0).map(|d| d * 1000);
            guard.snapshot.status = PlaybackStatus::Loading;
            guard.snapshot.song = Some(song);
            guard.snapshot.position_ms = 0;
            guard.snapshot.duration_ms = duration_ms;
            guard.snapshot.can_seek = false;
            guard.snapshot.ended_naturally = false;
            guard.snapshot.error = None;
            guard.mock_clock = None;
            (generation, guard.snapshot.clone())
        };
        if !self.mock_mode {
            self.send_if_running(PlayerCommand::Stop);
        }
        publish_snapshot(&self.event_bus, snap);
        generation
    }

    /// Report a loading error only if `generation` is still current.
    pub fn fail_loading(&self, generation: u64, error: String) -> bool {
        let snap = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if guard.generation != generation {
                return false;
            }
            guard.snapshot.status = PlaybackStatus::Error;
            guard.snapshot.can_seek = false;
            guard.snapshot.ended_naturally = false;
            guard.snapshot.error = Some(error);
            guard.mock_clock = None;
            guard.snapshot.clone()
        };
        publish_snapshot(&self.event_bus, snap);
        true
    }

    /// Decode and begin playing `bytes` for `song` if `generation` is still active.
    pub fn play_bytes(
        &self,
        generation: u64,
        song: SongInfo,
        bytes: Vec<u8>,
    ) -> Result<(), String> {
        {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if guard.generation != generation {
                return Ok(());
            }
        }
        let fallback_duration_ms = song.duration_s.filter(|&d| d > 0).map(|d| d * 1000);

        if self.mock_mode {
            let probed_duration = probe_audio_bytes(&bytes)?;
            let final_duration = probed_duration.or(fallback_duration_ms);
            let snap = {
                let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                if guard.generation != generation {
                    return Ok(());
                }
                guard.snapshot.status = PlaybackStatus::Playing;
                guard.snapshot.song = Some(song);
                guard.snapshot.position_ms = 0;
                guard.snapshot.duration_ms = final_duration;
                guard.snapshot.can_seek = true;
                guard.snapshot.ended_naturally = false;
                guard.snapshot.error = None;
                guard.mock_clock = Some(MockClockState {
                    started_at: Some(Instant::now()),
                    accumulated_ms: 0,
                    duration_ms: final_duration.unwrap_or(180_000),
                });
                guard.snapshot.clone()
            };
            publish_snapshot(&self.event_bus, snap);
            return Ok(());
        }

        let tx = self.ensure_worker_started()?;
        tx.send(PlayerCommand::Play {
            generation,
            song: Box::new(song),
            bytes,
            fallback_duration_ms,
        })
        .map_err(|_| "音频播放线程已停止".to_string())
    }

    /// Stream and play a local audio file directly from disk (`BufReader<File>`) without
    /// buffering the entire file into RAM or imposing an 80 MiB size cap.
    pub fn play_file(&self, generation: u64, song: SongInfo, path: PathBuf) -> Result<(), String> {
        {
            let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if guard.generation != generation {
                return Ok(());
            }
        }
        let fallback_duration_ms = song.duration_s.filter(|&d| d > 0).map(|d| d * 1000);

        if self.mock_mode {
            let probed_duration = probe_audio_file(&path)?;
            let final_duration = probed_duration.or(fallback_duration_ms);
            let snap = {
                let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                if guard.generation != generation {
                    return Ok(());
                }
                guard.snapshot.status = PlaybackStatus::Playing;
                guard.snapshot.song = Some(song);
                guard.snapshot.position_ms = 0;
                guard.snapshot.duration_ms = final_duration;
                guard.snapshot.can_seek = true;
                guard.snapshot.ended_naturally = false;
                guard.snapshot.error = None;
                guard.mock_clock = Some(MockClockState {
                    started_at: Some(Instant::now()),
                    accumulated_ms: 0,
                    duration_ms: final_duration.unwrap_or(180_000),
                });
                guard.snapshot.clone()
            };
            publish_snapshot(&self.event_bus, snap);
            return Ok(());
        }

        let tx = self.ensure_worker_started()?;
        tx.send(PlayerCommand::PlayFile {
            generation,
            song: Box::new(song),
            path,
            fallback_duration_ms,
        })
        .map_err(|_| "音频播放线程已停止".to_string())
    }

    pub fn pause(&self) -> PlaybackSnapshot {
        let mut changed = false;
        let snap = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if guard.snapshot.status == PlaybackStatus::Playing {
                if self.mock_mode {
                    if let Some(mc) = guard.mock_clock.as_mut() {
                        if let Some(started) = mc.started_at.take() {
                            mc.accumulated_ms = mc
                                .accumulated_ms
                                .saturating_add(started.elapsed().as_millis() as u64);
                            guard.snapshot.position_ms = mc.accumulated_ms;
                        }
                    }
                }
                guard.snapshot.status = PlaybackStatus::Paused;
                changed = true;
            }
            guard.snapshot.clone()
        };
        if changed {
            if !self.mock_mode {
                self.send_if_running(PlayerCommand::Pause);
            }
            publish_snapshot(&self.event_bus, snap.clone());
        }
        snap
    }

    pub fn resume(&self) -> PlaybackSnapshot {
        let mut changed = false;
        let snap = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if guard.snapshot.status == PlaybackStatus::Paused {
                if self.mock_mode {
                    if let Some(mc) = guard.mock_clock.as_mut() {
                        mc.started_at = Some(Instant::now());
                    }
                }
                guard.snapshot.status = PlaybackStatus::Playing;
                guard.snapshot.error = None;
                changed = true;
            }
            guard.snapshot.clone()
        };
        if changed {
            if !self.mock_mode {
                self.send_if_running(PlayerCommand::Resume);
            }
            publish_snapshot(&self.event_bus, snap.clone());
        }
        snap
    }

    pub fn toggle_pause(&self) -> PlaybackSnapshot {
        let status = self
            .shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot
            .status;
        match status {
            PlaybackStatus::Playing => self.pause(),
            PlaybackStatus::Paused => self.resume(),
            _ => self.snapshot(),
        }
    }

    pub fn stop(&self, clear_song: bool) -> PlaybackSnapshot {
        let snap = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.generation = guard.generation.saturating_add(1);
            guard.snapshot.status = PlaybackStatus::Idle;
            guard.snapshot.position_ms = 0;
            guard.snapshot.can_seek = false;
            guard.snapshot.ended_naturally = false;
            guard.snapshot.error = None;
            if clear_song {
                guard.snapshot.song = None;
                guard.snapshot.duration_ms = None;
            }
            guard.mock_clock = None;
            guard.snapshot.clone()
        };
        if !self.mock_mode {
            self.send_if_running(PlayerCommand::Stop);
        }
        publish_snapshot(&self.event_bus, snap.clone());
        snap
    }

    pub fn seek(&self, position_ms: u64) -> PlaybackSnapshot {
        let mut send_seek: Option<u64> = None;
        let snap = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(
                guard.snapshot.status,
                PlaybackStatus::Playing | PlaybackStatus::Paused
            ) {
                let clamped = match guard.snapshot.duration_ms {
                    Some(dur) if dur > 0 => position_ms.min(dur),
                    _ => position_ms,
                };
                guard.snapshot.position_ms = clamped;
                let is_playing = guard.snapshot.status == PlaybackStatus::Playing;
                if self.mock_mode {
                    if let Some(mc) = guard.mock_clock.as_mut() {
                        mc.accumulated_ms = clamped;
                        if is_playing {
                            mc.started_at = Some(Instant::now());
                        }
                    }
                } else {
                    send_seek = Some(clamped);
                }
            }
            guard.snapshot.clone()
        };
        if let Some(target) = send_seek {
            self.send_if_running(PlayerCommand::Seek {
                position_ms: target,
            });
        }
        publish_snapshot(&self.event_bus, snap.clone());
        snap
    }

    pub fn set_volume(&self, volume: f32) -> PlaybackSnapshot {
        let clamped = volume.clamp(0.0, 1.0);
        let (muted, snap) = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.snapshot.volume = clamped;
            if clamped > 0.0 && guard.snapshot.muted {
                guard.snapshot.muted = false;
            }
            (guard.snapshot.muted, guard.snapshot.clone())
        };
        if !self.mock_mode {
            self.send_if_running(PlayerCommand::SetVolume {
                volume: clamped,
                muted,
            });
        }
        publish_snapshot(&self.event_bus, snap.clone());
        snap
    }

    pub fn toggle_mute(&self) -> PlaybackSnapshot {
        let (volume, muted, snap) = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.snapshot.muted = !guard.snapshot.muted;
            (
                guard.snapshot.volume,
                guard.snapshot.muted,
                guard.snapshot.clone(),
            )
        };
        if !self.mock_mode {
            self.send_if_running(PlayerCommand::SetVolume { volume, muted });
        }
        publish_snapshot(&self.event_bus, snap.clone());
        snap
    }

    pub fn shutdown(&self) {
        {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.generation = guard.generation.saturating_add(1);
            guard.snapshot.status = PlaybackStatus::Idle;
            guard.snapshot.position_ms = 0;
            guard.snapshot.can_seek = false;
            guard.snapshot.ended_naturally = false;
            guard.mock_clock = None;
        }
        let slot = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut slot) = slot {
            let _ = slot.tx.send(PlayerCommand::Shutdown);
            if let Some(handle) = slot.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn send_if_running(&self, cmd: PlayerCommand) {
        let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref slot) = *guard {
            let _ = slot.tx.send(cmd);
        }
    }

    fn ensure_worker_started(&self) -> Result<Sender<PlayerCommand>, String> {
        let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        let worker_alive = guard
            .as_ref()
            .is_some_and(|slot| slot.handle.as_ref().is_none_or(|h| !h.is_finished()));
        if worker_alive {
            if let Some(ref slot) = *guard {
                return Ok(slot.tx.clone());
            }
        }
        if let Some(mut dead) = guard.take() {
            if let Some(h) = dead.handle.take() {
                let _ = h.join();
            }
        }
        let (tx, rx) = mpsc::channel();
        let shared = Arc::clone(&self.shared);
        let event_bus = Arc::clone(&self.event_bus);
        let handle = thread::Builder::new()
            .name("zusic-audio".to_string())
            .spawn(move || audio_worker_loop(rx, shared, event_bus))
            .map_err(|err| format!("无法启动音频播放线程: {err}"))?;
        let cloned_tx = tx.clone();
        *guard = Some(WorkerSlot {
            tx,
            handle: Some(handle),
        });
        Ok(cloned_tx)
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn publish_snapshot(event_bus: &EventBus, snapshot: PlaybackSnapshot) {
    event_bus.publish(AppEvent::PlaybackStateChanged {
        timestamp: now_epoch_seconds(),
        snapshot: Box::new(snapshot),
    });
}

fn effective_volume(volume: f32, muted: bool) -> f32 {
    if muted {
        0.0
    } else {
        volume.clamp(0.0, 1.0)
    }
}

fn acquire_sink_with_recovery(
    output_stream: &mut Option<(OutputStream, rodio::OutputStreamHandle)>,
) -> Result<Sink, String> {
    if output_stream.is_none() {
        let pair = OutputStream::try_default()
            .map_err(|err| format!("未检测到可用音频输出设备: {err}"))?;
        *output_stream = Some(pair);
    }
    if let Some((_, handle)) = output_stream.as_ref() {
        if let Ok(sink) = Sink::try_new(handle) {
            return Ok(sink);
        }
    }
    // Recover transparently from WASAPI default-device switch / headphone unplug / sleep-resume.
    *output_stream = None;
    let pair = OutputStream::try_default()
        .map_err(|err| format!("音频输出设备切换后重新初始化失败: {err}"))?;
    let sink = Sink::try_new(&pair.1).map_err(|err| format!("音频播放器初始化失败: {err}"))?;
    *output_stream = Some(pair);
    Ok(sink)
}

fn publish_worker_error(
    shared: &Arc<Mutex<SharedState>>,
    event_bus: &Arc<EventBus>,
    generation: u64,
    msg: String,
) {
    let snap = {
        let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
        if guard.generation != generation {
            return;
        }
        guard.snapshot.status = PlaybackStatus::Error;
        guard.snapshot.can_seek = false;
        guard.snapshot.ended_naturally = false;
        guard.snapshot.error = Some(msg);
        guard.snapshot.clone()
    };
    publish_snapshot(event_bus, snap);
}

fn audio_worker_loop(
    rx: Receiver<PlayerCommand>,
    shared: Arc<Mutex<SharedState>>,
    event_bus: Arc<EventBus>,
) {
    let mut output_stream: Option<(OutputStream, rodio::OutputStreamHandle)> = None;
    let mut active_sink: Option<Sink> = None;

    loop {
        let is_playing = {
            let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.snapshot.status == PlaybackStatus::Playing
        };

        let next_cmd = if is_playing && active_sink.is_some() {
            match rx.recv_timeout(PLAYING_POLL_INTERVAL) {
                Ok(cmd) => Some(cmd),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };

        if let Some(cmd) = next_cmd {
            match cmd {
                PlayerCommand::Shutdown => {
                    if let Some(sink) = active_sink.take() {
                        sink.stop();
                    }
                    drop(output_stream.take());
                    break;
                }
                PlayerCommand::Stop => {
                    if let Some(sink) = active_sink.take() {
                        sink.stop();
                    }
                    // Release WASAPI output stream immediately when stopped (0% idle audio CPU).
                    drop(output_stream.take());
                }
                PlayerCommand::Pause => {
                    if let Some(ref sink) = active_sink {
                        sink.pause();
                        let pos_ms = sink.get_pos().as_millis() as u64;
                        let snap = {
                            let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                            guard.snapshot.position_ms = pos_ms;
                            guard.snapshot.clone()
                        };
                        publish_snapshot(&event_bus, snap);
                    }
                }
                PlayerCommand::Resume => {
                    if let Some(ref sink) = active_sink {
                        sink.play();
                    }
                }
                PlayerCommand::Seek { position_ms } => {
                    if let Some(ref sink) = active_sink {
                        let seek_ok = match sink.try_seek(Duration::from_millis(position_ms)) {
                            Ok(()) => true,
                            Err(err) => {
                                tracing::debug!(
                                    "Audio preview seek to {}ms unsupported by format: {}",
                                    position_ms,
                                    err
                                );
                                false
                            }
                        };
                        let actual_pos_ms = sink.get_pos().as_millis() as u64;
                        let snap = {
                            let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                            guard.snapshot.position_ms = actual_pos_ms;
                            if !seek_ok {
                                guard.snapshot.can_seek = false;
                            }
                            guard.snapshot.clone()
                        };
                        publish_snapshot(&event_bus, snap);
                    }
                }
                PlayerCommand::SetVolume { volume, muted } => {
                    if let Some(ref sink) = active_sink {
                        sink.set_volume(effective_volume(volume, muted));
                    }
                }
                PlayerCommand::Play {
                    generation,
                    song,
                    bytes,
                    fallback_duration_ms,
                } => {
                    if let Some(sink) = active_sink.take() {
                        sink.stop();
                    }
                    let still_current = {
                        let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                        guard.generation == generation
                    };
                    if !still_current {
                        continue;
                    }
                    let decoder = match Decoder::new(Cursor::new(bytes)) {
                        Ok(dec) => dec,
                        Err(err) => {
                            publish_worker_error(
                                &shared,
                                &event_bus,
                                generation,
                                format!("无法解码该音频流: {err}"),
                            );
                            continue;
                        }
                    };
                    let duration_ms = decoder
                        .total_duration()
                        .map(|d| d.as_millis() as u64)
                        .or(fallback_duration_ms);
                    let sink = match acquire_sink_with_recovery(&mut output_stream) {
                        Ok(s) => s,
                        Err(msg) => {
                            publish_worker_error(&shared, &event_bus, generation, msg);
                            continue;
                        }
                    };
                    let snap = {
                        let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.generation != generation {
                            sink.stop();
                            continue;
                        }
                        sink.set_volume(effective_volume(
                            guard.snapshot.volume,
                            guard.snapshot.muted,
                        ));
                        sink.append(decoder);
                        sink.play();

                        guard.snapshot.status = PlaybackStatus::Playing;
                        guard.snapshot.song = Some(*song);
                        guard.snapshot.position_ms = 0;
                        guard.snapshot.duration_ms = duration_ms;
                        guard.snapshot.can_seek = true;
                        guard.snapshot.ended_naturally = false;
                        guard.snapshot.error = None;
                        guard.snapshot.clone()
                    };
                    active_sink = Some(sink);
                    publish_snapshot(&event_bus, snap);
                }
                PlayerCommand::PlayFile {
                    generation,
                    song,
                    path,
                    fallback_duration_ms,
                } => {
                    if let Some(sink) = active_sink.take() {
                        sink.stop();
                    }
                    let still_current = {
                        let guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                        guard.generation == generation
                    };
                    if !still_current {
                        continue;
                    }
                    let file = match File::open(&path) {
                        Ok(f) => f,
                        Err(err) => {
                            publish_worker_error(
                                &shared,
                                &event_bus,
                                generation,
                                format!("无法打开本地音频文件: {err}"),
                            );
                            continue;
                        }
                    };
                    let decoder = match Decoder::new(BufReader::new(file)) {
                        Ok(dec) => dec,
                        Err(err) => {
                            publish_worker_error(
                                &shared,
                                &event_bus,
                                generation,
                                format!("无法解码本地音频文件: {err}"),
                            );
                            continue;
                        }
                    };
                    let duration_ms = decoder
                        .total_duration()
                        .map(|d| d.as_millis() as u64)
                        .or(fallback_duration_ms);
                    let sink = match acquire_sink_with_recovery(&mut output_stream) {
                        Ok(s) => s,
                        Err(msg) => {
                            publish_worker_error(&shared, &event_bus, generation, msg);
                            continue;
                        }
                    };
                    let snap = {
                        let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.generation != generation {
                            sink.stop();
                            continue;
                        }
                        sink.set_volume(effective_volume(
                            guard.snapshot.volume,
                            guard.snapshot.muted,
                        ));
                        sink.append(decoder);
                        sink.play();

                        guard.snapshot.status = PlaybackStatus::Playing;
                        guard.snapshot.song = Some(*song);
                        guard.snapshot.position_ms = 0;
                        guard.snapshot.duration_ms = duration_ms;
                        guard.snapshot.can_seek = true;
                        guard.snapshot.ended_naturally = false;
                        guard.snapshot.error = None;
                        guard.snapshot.clone()
                    };
                    active_sink = Some(sink);
                    publish_snapshot(&event_bus, snap);
                }
            }
            continue;
        }

        // Periodic tick while actively playing: refresh position or detect track completion.
        if let Some(ref sink) = active_sink {
            if sink.empty() {
                active_sink = None;
                // Release WASAPI output stream once track completes naturally.
                drop(output_stream.take());
                let ended_snap = {
                    let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.snapshot.status == PlaybackStatus::Playing {
                        guard.snapshot.status = PlaybackStatus::Idle;
                        guard.snapshot.position_ms = 0;
                        guard.snapshot.can_seek = false;
                        guard.snapshot.ended_naturally = true;
                        Some(guard.snapshot.clone())
                    } else {
                        None
                    }
                };
                if let Some(snap) = ended_snap {
                    publish_snapshot(&event_bus, snap);
                }
            } else {
                let pos_ms = sink.get_pos().as_millis() as u64;
                let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                if guard.snapshot.status == PlaybackStatus::Playing {
                    guard.snapshot.position_ms = pos_ms;
                }
            }
        }
    }
}
