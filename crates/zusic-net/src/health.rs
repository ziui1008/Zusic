//! Per-client endpoint circuit-breaker / health tracking for third-party APIs.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const FAILURE_THRESHOLD: u32 = 2;
const NO_HIT_THRESHOLD: u32 = 6;
const DEFAULT_COOLDOWN: Duration = Duration::from_secs(90);

#[derive(Debug, Default)]
struct EndpointHealthState {
    consecutive_failures: u32,
    consecutive_no_hits: u32,
    total_requests: u64,
    success_count: u64,
    failure_count: u64,
    no_hit_count: u64,
    total_latency_ms: u64,
    last_latency_ms: Option<u64>,
    open_until: Option<Instant>,
    probe_in_flight: bool,
    probe_started_at: Option<Instant>,
    probe_generation: u64,
}

/// Read-only health snapshot for UI diagnostics and circuit-breaker monitoring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointHealthSnapshot {
    pub endpoint: String,
    pub total_requests: u64,
    pub success_count: u64,
    pub failure_count: u64,
    pub no_hit_count: u64,
    pub avg_latency_ms: u64,
    pub last_latency_ms: Option<u64>,
    pub consecutive_failures: u32,
    pub circuit_open: bool,
    pub remaining_cooldown_secs: u64,
    pub probe_in_flight: bool,
}

impl EndpointHealthSnapshot {
    pub fn success_rate_pct(&self) -> f32 {
        if self.total_requests == 0 {
            100.0
        } else {
            (self.success_count as f32 / self.total_requests as f32) * 100.0
        }
    }
}

/// RAII permit returned by [`EndpointHealthTracker::acquire_attempt`].
///
/// If dropped without calling [`Self::record_success`], [`Self::record_failure`], or
/// [`Self::record_no_hit`] (for example when an async task is aborted by early-stop
/// cancellation), `Drop` automatically releases ONLY its own half-open probe generation.
#[derive(Debug)]
pub struct AttemptPermit<'a> {
    tracker: &'a EndpointHealthTracker,
    key: String,
    probe_generation: Option<u64>,
    started_at: Instant,
    completed: bool,
}

impl<'a> AttemptPermit<'a> {
    pub fn record_success(mut self) {
        self.completed = true;
        let ms = self.started_at.elapsed().as_millis() as u64;
        self.tracker
            .record_success_with_latency(&self.key, Some(ms));
    }

    pub fn record_failure(mut self) {
        self.completed = true;
        let ms = self.started_at.elapsed().as_millis() as u64;
        self.tracker
            .record_failure_with_generation(&self.key, self.probe_generation, Some(ms));
    }

    pub fn record_no_hit(mut self) {
        self.completed = true;
        let ms = self.started_at.elapsed().as_millis() as u64;
        self.tracker
            .record_no_hit_with_generation(&self.key, self.probe_generation, Some(ms));
    }
}

impl Drop for AttemptPermit<'_> {
    fn drop(&mut self) {
        if !self.completed {
            if let Some(gen) = self.probe_generation {
                self.tracker.release_probe_if_generation(&self.key, gen);
            }
        }
    }
}

/// Thread-safe endpoint circuit breaker scoped to an `HttpClient` instance.
///
/// Policy:
/// - 2 consecutive failures open the circuit for `90s` (`DEFAULT_COOLDOWN`).
/// - When cooldown expires, transitions atomically to half-open (`probe_in_flight = true`)
///   for exactly one caller; concurrent callers continue getting `false` until that probe
///   records success or failure.
#[derive(Debug)]
pub struct EndpointHealthTracker {
    states: Mutex<HashMap<String, EndpointHealthState>>,
    cooldown: Duration,
}

impl Default for EndpointHealthTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl EndpointHealthTracker {
    pub fn new() -> Self {
        Self::with_cooldown(DEFAULT_COOLDOWN)
    }

    pub fn with_cooldown(cooldown: Duration) -> Self {
        Self {
            states: Mutex::new(HashMap::new()),
            cooldown,
        }
    }

    /// Acquires an RAII [`AttemptPermit`] if a request attempt is allowed for `key`.
    ///
    /// - Closed circuit: returns `Some(permit)`.
    /// - Open circuit before cooldown expires: returns `None`.
    /// - Open circuit after cooldown expires: atomically grants a single half-open probe
    ///   tagged with a unique `probe_generation`, automatically released if the future is dropped.
    pub fn acquire_attempt(&self, key: &str) -> Option<AttemptPermit<'_>> {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let Some(state) = states.get_mut(key) else {
            return Some(AttemptPermit {
                tracker: self,
                key: key.to_string(),
                probe_generation: None,
                started_at: now,
                completed: false,
            });
        };

        let Some(until) = state.open_until else {
            return Some(AttemptPermit {
                tracker: self,
                key: key.to_string(),
                probe_generation: None,
                started_at: now,
                completed: false,
            });
        };

        if now < until {
            return None;
        }

        if state.probe_in_flight {
            let stale = state
                .probe_started_at
                .is_some_and(|started| now.saturating_duration_since(started) >= self.cooldown);
            if !stale {
                return None;
            }
        }

        state.probe_generation = state.probe_generation.saturating_add(1);
        state.probe_in_flight = true;
        state.probe_started_at = Some(now);
        Some(AttemptPermit {
            tracker: self,
            key: key.to_string(),
            probe_generation: Some(state.probe_generation),
            started_at: now,
            completed: false,
        })
    }

    /// Returns `true` if a request attempt is allowed for `key`.
    ///
    /// - Closed circuit: returns `true`.
    /// - Open circuit before cooldown expires: returns `false`.
    /// - Open circuit after cooldown expires: atomically grants a single half-open probe
    ///   (`probe_in_flight = true`) and returns `true` for that caller only.
    pub fn try_acquire_attempt(&self, key: &str) -> bool {
        if let Some(mut permit) = self.acquire_attempt(key) {
            // Legacy callers manage probe release manually via record_*/release_probe.
            permit.completed = true;
            true
        } else {
            false
        }
    }

    /// Records a healthy response for `key`, resetting consecutive failures and closing the circuit.
    pub fn record_success(&self, key: &str) {
        self.record_success_with_latency(key, None);
    }

    pub fn record_success_with_latency(&self, key: &str, latency_ms: Option<u64>) {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let state = states.entry(key.to_string()).or_default();
        state.consecutive_failures = 0;
        state.consecutive_no_hits = 0;
        state.open_until = None;
        state.probe_in_flight = false;
        state.probe_started_at = None;
        state.total_requests = state.total_requests.saturating_add(1);
        state.success_count = state.success_count.saturating_add(1);
        if let Some(ms) = latency_ms {
            state.total_latency_ms = state.total_latency_ms.saturating_add(ms);
            state.last_latency_ms = Some(ms);
        }
    }

    /// Records a transport/server/corrupt-payload failure for `key`.
    /// Opens the circuit for `cooldown` once `consecutive_failures >= 2` (or immediately on
    /// failed half-open probe).
    pub fn record_failure(&self, key: &str) {
        self.record_failure_with_generation(key, None, None);
    }

    fn record_failure_with_generation(
        &self,
        key: &str,
        expected_gen: Option<u64>,
        latency_ms: Option<u64>,
    ) {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let state = states.entry(key.to_string()).or_default();
        let now = Instant::now();

        if let Some(gen) = expected_gen {
            if state.probe_in_flight && state.probe_generation != gen {
                // Stale probe after takeover; do not corrupt the active probe.
                return;
            }
        }

        state.total_requests = state.total_requests.saturating_add(1);
        state.failure_count = state.failure_count.saturating_add(1);
        if let Some(ms) = latency_ms {
            state.total_latency_ms = state.total_latency_ms.saturating_add(ms);
            state.last_latency_ms = Some(ms);
        }

        if state.probe_in_flight {
            state.probe_in_flight = false;
            state.probe_started_at = None;
            state.consecutive_failures = state
                .consecutive_failures
                .saturating_add(1)
                .max(FAILURE_THRESHOLD);
            state.open_until = Some(now + self.cooldown);
            return;
        }

        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        if state.consecutive_failures >= FAILURE_THRESHOLD {
            state.open_until = Some(now + self.cooldown);
        }
    }

    fn record_no_hit_with_generation(
        &self,
        key: &str,
        expected_gen: Option<u64>,
        latency_ms: Option<u64>,
    ) {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let state = states.entry(key.to_string()).or_default();
        if let Some(gen) = expected_gen {
            if state.probe_in_flight && state.probe_generation == gen {
                state.probe_in_flight = false;
                state.probe_started_at = None;
            }
        }
        state.total_requests = state.total_requests.saturating_add(1);
        state.no_hit_count = state.no_hit_count.saturating_add(1);
        if let Some(ms) = latency_ms {
            state.total_latency_ms = state.total_latency_ms.saturating_add(ms);
            state.last_latency_ms = Some(ms);
        }
        state.consecutive_no_hits = state.consecutive_no_hits.saturating_add(1);
        if state.consecutive_no_hits >= NO_HIT_THRESHOLD {
            state.open_until = Some(Instant::now() + self.cooldown);
        }
    }

    fn release_probe_if_generation(&self, key: &str, expected_gen: u64) {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = states.get_mut(key) {
            if state.probe_in_flight && state.probe_generation == expected_gen {
                state.probe_in_flight = false;
                state.probe_started_at = None;
            }
        }
    }

    /// Releases an in-flight half-open probe without altering failure counts (e.g. on cancellation).
    pub fn release_probe(&self, key: &str) {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = states.get_mut(key) {
            state.probe_in_flight = false;
            state.probe_started_at = None;
        }
    }

    /// Read-only inspection helper: returns `true` when `key`'s circuit is currently open in cooldown.
    pub fn is_circuit_open(&self, key: &str) -> bool {
        let states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        states
            .get(key)
            .and_then(|s| s.open_until)
            .is_some_and(|until| Instant::now() < until)
    }

    /// Return sorted snapshots of all tracked endpoints (latency, success rate, circuit state).
    pub fn snapshot(&self) -> Vec<EndpointHealthSnapshot> {
        let states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let mut out: Vec<EndpointHealthSnapshot> = states
            .iter()
            .map(|(endpoint, s)| {
                let remaining_cooldown_secs = s
                    .open_until
                    .filter(|&until| until > now)
                    .map(|until| until.saturating_duration_since(now).as_secs().max(1))
                    .unwrap_or(0);
                let avg_latency_ms = s
                    .total_latency_ms
                    .checked_div(s.total_requests)
                    .unwrap_or(0);
                EndpointHealthSnapshot {
                    endpoint: endpoint.clone(),
                    total_requests: s.total_requests,
                    success_count: s.success_count,
                    failure_count: s.failure_count,
                    no_hit_count: s.no_hit_count,
                    avg_latency_ms,
                    last_latency_ms: s.last_latency_ms,
                    consecutive_failures: s.consecutive_failures,
                    circuit_open: remaining_cooldown_secs > 0,
                    remaining_cooldown_secs,
                    probe_in_flight: s.probe_in_flight,
                }
            })
            .collect();
        out.sort_by(|a, b| a.endpoint.cmp(&b.endpoint));
        out
    }

    /// Manually clear circuit-breaker cooldown for a single endpoint while preserving history.
    pub fn reset_endpoint(&self, key: &str) {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = states.get_mut(key) {
            state.consecutive_failures = 0;
            state.consecutive_no_hits = 0;
            state.open_until = None;
            state.probe_in_flight = false;
            state.probe_started_at = None;
        }
    }

    /// Clears all tracked endpoint states.
    pub fn reset(&self) {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        states.clear();
    }
}
