//! Pure-Rust audio preview player backed by `rodio` + `symphonia`.
//!
//! Owns a lazily-spawned dedicated audio thread so WASAPI `OutputStream` stays thread-affine
//! and consumes 0% CPU whenever playback is Idle, Paused, or Error.

use std::fs::File;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rodio::cpal::traits::{DeviceTrait, HostTrait};
use rodio::{Decoder, OutputStream, Sink, Source};

/// Enumerate available system audio output device names (sorted & deduplicated).
pub fn list_audio_output_devices() -> Vec<String> {
    let host = rodio::cpal::default_host();
    let Ok(devices) = host.output_devices() else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for dev in devices {
        if let Ok(name) = dev.name() {
            let trimmed = name.trim().to_string();
            if !trimmed.is_empty() && !names.iter().any(|n| n == &trimmed) {
                names.push(trimmed);
            }
        }
    }
    names.sort();
    names
}
use zusic_core::{
    now_epoch_seconds, AppEvent, EventBus, PlaybackSnapshot, PlaybackStatus, SongInfo,
};

const PLAYING_POLL_INTERVAL: Duration = Duration::from_millis(80);
const SPECTRUM_BANDS: usize = 16;
const SPECTRUM_WINDOW: usize = 256;
const SPECTRUM_FREQS_HZ: [f32; SPECTRUM_BANDS] = [
    65.0, 95.0, 140.0, 200.0, 290.0, 420.0, 600.0, 860.0, 1220.0, 1750.0, 2500.0, 3550.0, 5000.0,
    7000.0, 9500.0, 12500.0,
];

type SharedSpectrum = Arc<[AtomicU32; SPECTRUM_BANDS]>;

fn new_shared_spectrum() -> SharedSpectrum {
    Arc::new(std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())))
}

fn clear_shared_spectrum(spec: &SharedSpectrum) {
    let zero = 0.0_f32.to_bits();
    for slot in spec.iter() {
        slot.store(zero, Ordering::Relaxed);
    }
}

fn read_shared_spectrum(spec: &SharedSpectrum) -> [f32; SPECTRUM_BANDS] {
    std::array::from_fn(|i| f32::from_bits(spec[i].load(Ordering::Relaxed)).clamp(0.0, 1.0))
}

fn mock_spectrum_for_position(position_ms: u64) -> [f32; SPECTRUM_BANDS] {
    let t = position_ms as f32 * 0.004;
    std::array::from_fn(|i| {
        let fi = i as f32;
        let bass_bias = 1.0 - (fi / SPECTRUM_BANDS as f32) * 0.35;
        let wave = ((t * (1.1 + fi * 0.23) + fi * 0.7).sin() * 0.5 + 0.5) * 0.65
            + ((t * (0.65 + fi * 0.11) - fi * 0.4).cos() * 0.5 + 0.5) * 0.35;
        (wave * bass_bias * 0.85).clamp(0.05, 0.95)
    })
}

/// Zero-allocation real-time 16-band spectrum analyzer tap wrapping any `rodio::Source`.
struct SpectrumTapSource<S>
where
    S: Source<Item = f32>,
{
    inner: S,
    shared: SharedSpectrum,
    channels: usize,
    channel_idx: usize,
    mono_acc: f32,
    buf: [f32; SPECTRUM_WINDOW],
    buf_len: usize,
    coeffs: [f32; SPECTRUM_BANDS],
    smoothed: [f32; SPECTRUM_BANDS],
}

impl<S> SpectrumTapSource<S>
where
    S: Source<Item = f32>,
{
    fn new(inner: S, shared: SharedSpectrum) -> Self {
        let sr = inner.sample_rate().max(8_000) as f32;
        let channels = usize::from(inner.channels().max(1));
        let coeffs = std::array::from_fn(|i| {
            let freq = SPECTRUM_FREQS_HZ[i].min(sr * 0.45);
            let omega = 2.0 * std::f32::consts::PI * freq / sr;
            2.0 * omega.cos()
        });
        Self {
            inner,
            shared,
            channels,
            channel_idx: 0,
            mono_acc: 0.0,
            buf: [0.0; SPECTRUM_WINDOW],
            buf_len: 0,
            coeffs,
            smoothed: [0.0; SPECTRUM_BANDS],
        }
    }

    fn flush_window(&mut self) {
        let inv_n = 1.0 / (SPECTRUM_WINDOW as f32);
        let half = (SPECTRUM_WINDOW as f32) * 0.5;
        for band in 0..SPECTRUM_BANDS {
            let coeff = self.coeffs[band];
            let mut s1 = 0.0_f32;
            let mut s2 = 0.0_f32;
            for (k, &sample) in self.buf.iter().enumerate() {
                let w = 1.0 - ((k as f32 - half) / half).abs();
                let s0 = sample * w + coeff * s1 - s2;
                s2 = s1;
                s1 = s0;
            }
            let power = (s1 * s1 + s2 * s2 - coeff * s1 * s2).max(0.0);
            let mag = power.sqrt() * inv_n * 2.0;
            let tilt = 1.0 + (band as f32 / SPECTRUM_BANDS as f32) * 1.65;
            let norm = ((mag * 18.0 * tilt).ln_1p() / 2.45).clamp(0.0, 1.0);
            let prev = self.smoothed[band];
            let next = if norm > prev {
                prev + (norm - prev) * 0.62
            } else {
                prev + (norm - prev) * 0.24
            };
            self.smoothed[band] = next;
            self.shared[band].store(next.to_bits(), Ordering::Relaxed);
        }
        self.buf_len = 0;
    }
}

impl<S> Iterator for SpectrumTapSource<S>
where
    S: Source<Item = f32>,
{
    type Item = f32;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let sample = self.inner.next()?;
        self.mono_acc += sample;
        self.channel_idx += 1;
        if self.channel_idx >= self.channels {
            let mono = self.mono_acc / (self.channels as f32);
            self.mono_acc = 0.0;
            self.channel_idx = 0;
            self.buf[self.buf_len] = mono;
            self.buf_len += 1;
            if self.buf_len >= SPECTRUM_WINDOW {
                self.flush_window();
            }
        }
        Some(sample)
    }
}

impl<S> Source for SpectrumTapSource<S>
where
    S: Source<Item = f32>,
{
    #[inline]
    fn current_frame_len(&self) -> Option<usize> {
        self.inner.current_frame_len()
    }

    #[inline]
    fn channels(&self) -> u16 {
        self.inner.channels()
    }

    #[inline]
    fn sample_rate(&self) -> u32 {
        self.inner.sample_rate()
    }

    #[inline]
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }

    #[inline]
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        self.buf_len = 0;
        self.channel_idx = 0;
        self.mono_acc = 0.0;
        self.inner.try_seek(pos)
    }
}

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
        initial_position_ms: Option<u64>,
    },
    PlayFile {
        generation: u64,
        song: Box<SongInfo>,
        path: PathBuf,
        fallback_duration_ms: Option<u64>,
        initial_position_ms: Option<u64>,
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
    SetOutputDevice,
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
    position_anchor: Option<(Instant, u64)>,
    preferred_output_device: Option<String>,
}

struct WorkerSlot {
    tx: Sender<PlayerCommand>,
    handle: Option<JoinHandle<()>>,
}

/// Thread-safe pure-Rust audio preview controller.
pub struct AudioPlayer {
    event_bus: Arc<EventBus>,
    shared: Arc<Mutex<SharedState>>,
    spectrum: SharedSpectrum,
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
                position_anchor: None,
                preferred_output_device: None,
            })),
            spectrum: new_shared_spectrum(),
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
                position_anchor: None,
                preferred_output_device: None,
            })),
            spectrum: new_shared_spectrum(),
            worker: Mutex::new(None),
            mock_mode: true,
        }
    }

    /// Current playback snapshot. Interpolates millisecond-smooth playback position & live spectrum
    /// while playing without blocking on the audio worker thread.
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
                        guard.snapshot.spectrum = [0.0; SPECTRUM_BANDS];
                        if let Some(mc) = guard.mock_clock.as_mut() {
                            mc.started_at = None;
                            mc.accumulated_ms = 0;
                        }
                        emit_ended = Some(guard.snapshot.clone());
                    } else {
                        guard.snapshot.position_ms = pos;
                        guard.snapshot.spectrum = mock_spectrum_for_position(pos);
                    }
                }
            } else if !self.mock_mode && guard.snapshot.status == PlaybackStatus::Playing {
                if let Some((anchor_at, anchor_ms)) = guard.position_anchor {
                    let interp = anchor_ms.saturating_add(anchor_at.elapsed().as_millis() as u64);
                    let capped = match guard.snapshot.duration_ms {
                        Some(dur) if dur > 0 => interp.min(dur),
                        _ => interp,
                    };
                    guard.snapshot.position_ms = capped;
                }
                guard.snapshot.spectrum = read_shared_spectrum(&self.spectrum);
            } else {
                guard.snapshot.spectrum = [0.0; SPECTRUM_BANDS];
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
            guard.snapshot.spectrum = [0.0; SPECTRUM_BANDS];
            guard.snapshot.error = None;
            guard.mock_clock = None;
            guard.position_anchor = None;
            (generation, guard.snapshot.clone())
        };
        clear_shared_spectrum(&self.spectrum);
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
        self.play_bytes_from(generation, song, bytes, None)
    }

    /// Decode and begin playing `bytes` for `song`, optionally seeking to `initial_position_ms`.
    pub fn play_bytes_from(
        &self,
        generation: u64,
        song: SongInfo,
        bytes: Vec<u8>,
        initial_position_ms: Option<u64>,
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
            let start_pos = initial_position_ms
                .unwrap_or(0)
                .min(final_duration.unwrap_or(u64::MAX));
            let snap = {
                let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                if guard.generation != generation {
                    return Ok(());
                }
                guard.snapshot.status = PlaybackStatus::Playing;
                guard.snapshot.song = Some(song);
                guard.snapshot.position_ms = start_pos;
                guard.snapshot.duration_ms = final_duration;
                guard.snapshot.can_seek = true;
                guard.snapshot.ended_naturally = false;
                guard.snapshot.error = None;
                guard.mock_clock = Some(MockClockState {
                    started_at: Some(Instant::now()),
                    accumulated_ms: start_pos,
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
            initial_position_ms,
        })
        .map_err(|_| "音频播放线程已停止".to_string())
    }

    /// Stream and play a local audio file directly from disk (`BufReader<File>`) without
    /// buffering the entire file into RAM or imposing an 80 MiB size cap.
    pub fn play_file(&self, generation: u64, song: SongInfo, path: PathBuf) -> Result<(), String> {
        self.play_file_from(generation, song, path, None)
    }

    /// Stream and play a local audio file directly from disk, optionally seeking to `initial_position_ms`.
    pub fn play_file_from(
        &self,
        generation: u64,
        song: SongInfo,
        path: PathBuf,
        initial_position_ms: Option<u64>,
    ) -> Result<(), String> {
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
            let start_pos = initial_position_ms
                .unwrap_or(0)
                .min(final_duration.unwrap_or(u64::MAX));
            let snap = {
                let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                if guard.generation != generation {
                    return Ok(());
                }
                guard.snapshot.status = PlaybackStatus::Playing;
                guard.snapshot.song = Some(song);
                guard.snapshot.position_ms = start_pos;
                guard.snapshot.duration_ms = final_duration;
                guard.snapshot.can_seek = true;
                guard.snapshot.ended_naturally = false;
                guard.snapshot.error = None;
                guard.mock_clock = Some(MockClockState {
                    started_at: Some(Instant::now()),
                    accumulated_ms: start_pos,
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
            initial_position_ms,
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
                guard.snapshot.spectrum = [0.0; SPECTRUM_BANDS];
                guard.position_anchor = None;
                changed = true;
            }
            guard.snapshot.clone()
        };
        if changed {
            clear_shared_spectrum(&self.spectrum);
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
                let cur_pos = guard.snapshot.position_ms;
                guard.position_anchor = Some((Instant::now(), cur_pos));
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

    pub fn set_output_device(&self, device_name: Option<String>) {
        let cleaned = device_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if guard.preferred_output_device == cleaned {
                return;
            }
            guard.preferred_output_device = cleaned.clone();
        }
        if !self.mock_mode {
            let guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(slot) = guard.as_ref() {
                let _ = slot.tx.send(PlayerCommand::SetOutputDevice);
            }
        }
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
        let spectrum = Arc::clone(&self.spectrum);
        let handle = thread::Builder::new()
            .name("zusic-audio".to_string())
            .spawn(move || audio_worker_loop(rx, shared, event_bus, spectrum))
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

fn try_open_preferred_output_stream(
    preferred_device: Option<&str>,
) -> Result<(OutputStream, rodio::OutputStreamHandle), String> {
    if let Some(target_name) = preferred_device.map(str::trim).filter(|s| !s.is_empty()) {
        let host = rodio::cpal::default_host();
        if let Ok(devices) = host.output_devices() {
            for dev in devices {
                if dev.name().ok().as_deref().map(str::trim) == Some(target_name) {
                    match OutputStream::try_from_device(&dev) {
                        Ok(pair) => return Ok(pair),
                        Err(err) => {
                            tracing::warn!(
                                "Failed to open selected audio output device `{target_name}` ({err}); falling back to default"
                            );
                        }
                    }
                    break;
                }
            }
        }
    }
    OutputStream::try_default().map_err(|err| format!("未检测到可用音频输出设备: {err}"))
}

fn acquire_sink_with_recovery(
    output_stream: &mut Option<(OutputStream, rodio::OutputStreamHandle)>,
    preferred_device: Option<&str>,
) -> Result<Sink, String> {
    if output_stream.is_none() {
        let pair = try_open_preferred_output_stream(preferred_device)?;
        *output_stream = Some(pair);
    }
    if let Some((_, handle)) = output_stream.as_ref() {
        if let Ok(sink) = Sink::try_new(handle) {
            return Ok(sink);
        }
    }
    // Recover transparently from WASAPI default-device switch / headphone unplug / sleep-resume.
    *output_stream = None;
    let pair = try_open_preferred_output_stream(preferred_device)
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
    spectrum: SharedSpectrum,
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
                    clear_shared_spectrum(&spectrum);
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
                            if guard.snapshot.status == PlaybackStatus::Playing {
                                guard.position_anchor = Some((Instant::now(), actual_pos_ms));
                            } else {
                                guard.position_anchor = None;
                            }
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
                PlayerCommand::SetOutputDevice => {
                    // Drop cached WASAPI stream so the next playback immediately opens the newly selected device.
                    if let Some(sink) = active_sink.take() {
                        sink.stop();
                    }
                    clear_shared_spectrum(&spectrum);
                    drop(output_stream.take());
                }
                PlayerCommand::Play {
                    generation,
                    song,
                    bytes,
                    fallback_duration_ms,
                    initial_position_ms,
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
                    let preferred_dev = {
                        shared
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .preferred_output_device
                            .clone()
                    };
                    let sink = match acquire_sink_with_recovery(
                        &mut output_stream,
                        preferred_dev.as_deref(),
                    ) {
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
                        clear_shared_spectrum(&spectrum);
                        let tapped = SpectrumTapSource::new(
                            decoder.convert_samples::<f32>(),
                            Arc::clone(&spectrum),
                        );
                        sink.append(tapped);
                        let mut actual_start_ms = 0u64;
                        if let Some(pos_ms) = initial_position_ms.filter(|&p| p > 0) {
                            if sink.try_seek(Duration::from_millis(pos_ms)).is_ok() {
                                actual_start_ms = sink.get_pos().as_millis() as u64;
                            }
                        }
                        sink.play();

                        guard.snapshot.status = PlaybackStatus::Playing;
                        guard.snapshot.song = Some(*song);
                        guard.snapshot.position_ms = actual_start_ms;
                        guard.snapshot.duration_ms = duration_ms;
                        guard.snapshot.can_seek = true;
                        guard.snapshot.ended_naturally = false;
                        guard.snapshot.spectrum = [0.0; SPECTRUM_BANDS];
                        guard.snapshot.error = None;
                        guard.position_anchor = Some((Instant::now(), actual_start_ms));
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
                    initial_position_ms,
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
                    let preferred_dev = {
                        shared
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .preferred_output_device
                            .clone()
                    };
                    let sink = match acquire_sink_with_recovery(
                        &mut output_stream,
                        preferred_dev.as_deref(),
                    ) {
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
                        clear_shared_spectrum(&spectrum);
                        let tapped = SpectrumTapSource::new(
                            decoder.convert_samples::<f32>(),
                            Arc::clone(&spectrum),
                        );
                        sink.append(tapped);
                        let mut actual_start_ms = 0u64;
                        if let Some(pos_ms) = initial_position_ms.filter(|&p| p > 0) {
                            if sink.try_seek(Duration::from_millis(pos_ms)).is_ok() {
                                actual_start_ms = sink.get_pos().as_millis() as u64;
                            }
                        }
                        sink.play();

                        guard.snapshot.status = PlaybackStatus::Playing;
                        guard.snapshot.song = Some(*song);
                        guard.snapshot.position_ms = actual_start_ms;
                        guard.snapshot.duration_ms = duration_ms;
                        guard.snapshot.can_seek = true;
                        guard.snapshot.ended_naturally = false;
                        guard.snapshot.spectrum = [0.0; SPECTRUM_BANDS];
                        guard.snapshot.error = None;
                        guard.position_anchor = Some((Instant::now(), actual_start_ms));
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
                clear_shared_spectrum(&spectrum);
                // Release WASAPI output stream once track completes naturally.
                drop(output_stream.take());
                let ended_snap = {
                    let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.snapshot.status == PlaybackStatus::Playing {
                        guard.snapshot.status = PlaybackStatus::Idle;
                        guard.snapshot.position_ms = 0;
                        guard.snapshot.can_seek = false;
                        guard.snapshot.ended_naturally = true;
                        guard.snapshot.spectrum = [0.0; SPECTRUM_BANDS];
                        guard.position_anchor = None;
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
                    guard.position_anchor = Some((Instant::now(), pos_ms));
                    guard.snapshot.spectrum = read_shared_spectrum(&spectrum);
                }
            }
        }
    }
}
