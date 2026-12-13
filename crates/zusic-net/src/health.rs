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
    open_until: Option<Instant>,
    probe_in_flight: bool,
    probe_started_at: Option<Instant>,
    probe_generation: u64,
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
    completed: bool,
}

impl<'a> AttemptPermit<'a> {
    pub fn record_success(mut self) {
        self.completed = true;
        self.tracker.record_success(&self.key);
    }

    pub fn record_failure(mut self) {
        self.completed = true;
        self.tracker
            .record_failure_with_generation(&self.key, self.probe_generation);
    }

    pub fn record_no_hit(mut self) {
        self.completed = true;
        self.tracker
            .record_no_hit_with_generation(&self.key, self.probe_generation);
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
        let Some(state) = states.get_mut(key) else {
            return Some(AttemptPermit {
                tracker: self,
                key: key.to_string(),
                probe_generation: None,
                completed: false,
            });
        };

        let Some(until) = state.open_until else {
            return Some(AttemptPermit {
                tracker: self,
                key: key.to_string(),
                probe_generation: None,
                completed: false,
            });
        };

        let now = Instant::now();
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
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        states.remove(key);
    }

    /// Records a transport/server/corrupt-payload failure for `key`.
    /// Opens the circuit for `cooldown` once `consecutive_failures >= 2` (or immediately on
    /// failed half-open probe).
    pub fn record_failure(&self, key: &str) {
        self.record_failure_with_generation(key, None);
    }

    fn record_failure_with_generation(&self, key: &str, expected_gen: Option<u64>) {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let state = states.entry(key.to_string()).or_default();
        let now = Instant::now();

        if let Some(gen) = expected_gen {
            if state.probe_in_flight && state.probe_generation != gen {
                // Stale probe after takeover; do not corrupt the active probe.
                return;
            }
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

    fn record_no_hit_with_generation(&self, key: &str, expected_gen: Option<u64>) {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let state = states.entry(key.to_string()).or_default();
        if let Some(gen) = expected_gen {
            if state.probe_in_flight && state.probe_generation == gen {
                state.probe_in_flight = false;
                state.probe_started_at = None;
            }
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

    /// Clears all tracked endpoint states.
    pub fn reset(&self) {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        states.clear();
    }
}
