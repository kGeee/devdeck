//! Background work plumbing.
//!
//! The UI thread never blocks on a subprocess, the network or the disk. Work
//! runs on plain threads and lands in a `Loader` slot; the UI reads whatever
//! is there each frame. Worker threads call `repaint()` when something
//! changed, so an idle window costs no CPU.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

static CTX: OnceLock<eframe::egui::Context> = OnceLock::new();

pub fn set_ctx(ctx: &eframe::egui::Context) {
    let _ = CTX.set(ctx.clone());
}

/// Ask the UI to redraw. Cheap and safe to call from any thread.
pub fn repaint() {
    if let Some(ctx) = CTX.get() {
        ctx.request_repaint();
    }
}

pub fn spawn<F: FnOnce() + Send + 'static>(f: F) {
    std::thread::spawn(f);
}

struct Slot<T> {
    value: Option<T>,
    loading: bool,
    at: Option<Instant>,
    /// Bumped on every request so a slow, superseded load cannot overwrite a
    /// newer one when it finally finishes.
    generation: u64,
}

/// A value produced in the background, with its age and in-flight state.
pub struct Loader<T> {
    slot: Arc<Mutex<Slot<T>>>,
}

impl<T> Clone for Loader<T> {
    fn clone(&self) -> Self {
        Self { slot: self.slot.clone() }
    }
}

impl<T: Send + 'static> Default for Loader<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Send + 'static> Loader<T> {
    pub fn new() -> Self {
        Self { slot: Arc::new(Mutex::new(Slot { value: None, loading: false, at: None, generation: 0 })) }
    }

    /// Start a load unless one is already running.
    pub fn request<F: FnOnce() -> T + Send + 'static>(&self, f: F) {
        let gen = {
            let mut s = self.slot.lock().unwrap();
            if s.loading {
                return;
            }
            s.loading = true;
            s.generation += 1;
            s.generation
        };
        let slot = self.slot.clone();
        spawn(move || {
            let v = f();
            let mut s = slot.lock().unwrap();
            if s.generation == gen {
                s.value = Some(v);
                s.loading = false;
                s.at = Some(Instant::now());
            }
            drop(s);
            repaint();
        });
    }

    /// Start a load even if one is in flight; the older one is discarded.
    pub fn force<F: FnOnce() -> T + Send + 'static>(&self, f: F) {
        self.slot.lock().unwrap().loading = false;
        self.request(f);
    }

    /// Request when the value is missing or older than `ttl`.
    pub fn ensure<F: FnOnce() -> T + Send + 'static>(&self, ttl: Duration, f: F) {
        let stale = {
            let s = self.slot.lock().unwrap();
            !s.loading && s.at.map(|a| a.elapsed() >= ttl).unwrap_or(true)
        };
        if stale {
            self.request(f);
        }
    }

    pub fn loading(&self) -> bool {
        self.slot.lock().unwrap().loading
    }

    pub fn has(&self) -> bool {
        self.slot.lock().unwrap().value.is_some()
    }

    pub fn clear(&self) {
        let mut s = self.slot.lock().unwrap();
        s.value = None;
        s.at = None;
        s.loading = false;
        s.generation += 1;
    }

    /// Mark stale so the next `ensure` reloads, keeping the current value
    /// on screen until the new one arrives.
    pub fn invalidate(&self) {
        self.slot.lock().unwrap().at = None;
    }

    pub fn with<R>(&self, f: impl FnOnce(Option<&T>) -> R) -> R {
        let s = self.slot.lock().unwrap();
        f(s.value.as_ref())
    }

    pub fn set(&self, v: T) {
        let mut s = self.slot.lock().unwrap();
        s.value = Some(v);
        s.at = Some(Instant::now());
        s.loading = false;
        s.generation += 1;
    }
}

impl<T: Clone + Send + 'static> Loader<T> {
    pub fn get(&self) -> Option<T> {
        self.slot.lock().unwrap().value.clone()
    }
}

/// Outcome of a one-shot mutation (commit, merge…) for the UI to show.
#[derive(Clone, Debug)]
pub enum Outcome {
    Ok(String),
    Err(String),
}

/// A mutation run off the UI thread, polled for its result.
pub struct Job {
    slot: Arc<Mutex<Option<Outcome>>>,
    running: Arc<Mutex<bool>>,
}

impl Default for Job {
    fn default() -> Self {
        Self { slot: Arc::new(Mutex::new(None)), running: Arc::new(Mutex::new(false)) }
    }
}

impl Job {
    pub fn run<F: FnOnce() -> Result<String, String> + Send + 'static>(&self, f: F) {
        {
            let mut r = self.running.lock().unwrap();
            if *r {
                return;
            }
            *r = true;
        }
        *self.slot.lock().unwrap() = None;
        let slot = self.slot.clone();
        let running = self.running.clone();
        spawn(move || {
            let out = match f() {
                Ok(s) => Outcome::Ok(s),
                Err(e) => Outcome::Err(e),
            };
            *slot.lock().unwrap() = Some(out);
            *running.lock().unwrap() = false;
            repaint();
        });
    }

    pub fn running(&self) -> bool {
        *self.running.lock().unwrap()
    }

    /// Take a finished outcome exactly once.
    pub fn take(&self) -> Option<Outcome> {
        if self.running() {
            return None;
        }
        self.slot.lock().unwrap().take()
    }
}

/// Periodic tick helper for polling.
pub struct Every {
    last: Option<Instant>,
    period: Duration,
}

impl Every {
    pub fn new(period: Duration) -> Self {
        Self { last: None, period }
    }
    pub fn due(&mut self) -> bool {
        if self.last.map(|l| l.elapsed() >= self.period).unwrap_or(true) {
            self.last = Some(Instant::now());
            true
        } else {
            false
        }
    }
    pub fn period(&self) -> Duration {
        self.period
    }
}

pub fn wait(d: Duration) {
    std::thread::sleep(d);
}
