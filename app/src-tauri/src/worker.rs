//! One thread per connected sampler, owning its `Sampler`. Commands send it
//! closures and await the result. Every 200 ms, between jobs, it sends a
//! keep-alive, as ak.Sys does, and every 2 s it checks which multi the
//! sampler is playing.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use s5k::{Sampler, Transport};
use tokio::sync::oneshot;

use crate::disk::DiskPos;

pub type Device = Sampler<Box<dyn Transport + Send>>;

/// The connection, if any, and where its disk tools are pointed.
#[derive(Default)]
pub struct Session {
    pub device: Option<Device>,
    /// The selected disk and current folder, as last set by `disk::goto`.
    /// `None` when unknown (after an error or a reconnect).
    pub disk_at: Option<DiskPos>,
    /// What the multi editor shows as playing, as last reported.
    pub activity: Activity,
    /// Check the playing multi at the next idle moment rather than waiting
    /// for the next 2 s check.
    pub recheck_playing: bool,
}

/// The sampler's playing multi and its parts' voice counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Activity {
    /// The multi being played: `None` outside Multi play mode, with no
    /// multis, or before the first check.
    pub playing: Option<String>,
    /// Voices each part of the playing multi is playing (index 0 = part 1);
    /// empty before the first keep-alive with counts.
    pub voices: Vec<u8>,
}

type Job = Box<dyn FnOnce(&mut Session) + Send>;

const KEEP_ALIVE: Duration = Duration::from_millis(200);
/// How often the playing multi is checked while idle, as ak.Sys does every 4 s.
const PLAYING_CHECK: Duration = Duration::from_secs(2);
/// Consecutive keep-alive failures before the connection is dropped.
const MAX_FAILURES: u32 = 3;

pub struct Worker {
    jobs: mpsc::Sender<Job>,
}

pub type CmdResult<T> = Result<T, String>;

/// What the thread reports on its own, from keep-alives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Keep-alives stopped working.
    Lost(String),
    /// Something in memory was created, deleted or renamed, possibly on the
    /// front panel.
    MemoryChanged,
    /// The playing multi or its parts' voice counts changed.
    Activity(Activity),
}

impl Worker {
    /// Starts the thread, which reports `Event`s to `on_event`. The thread
    /// ends when the `Worker` is dropped.
    pub fn spawn(name: &str, on_event: impl Fn(Event) + Send + 'static) -> Self {
        let (jobs, rx) = mpsc::channel::<Job>();
        thread::Builder::new()
            .name(format!("sampler {name}"))
            .spawn(move || run(rx, on_event))
            .expect("cannot start a sampler thread");
        Self { jobs }
    }

    /// Runs `f` on the worker thread with the session.
    pub async fn call<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Session) -> CmdResult<R> + Send + 'static,
    ) -> CmdResult<R> {
        let (tx, rx) = oneshot::channel();
        let job: Job = Box::new(move |session| {
            let result = catch_unwind(AssertUnwindSafe(|| f(session)))
                .unwrap_or_else(|_| Err("internal error in the sampler thread".into()));
            let _ = tx.send(result);
        });
        self.jobs
            .send(job)
            .map_err(|_| "the sampler thread has stopped".to_string())?;
        rx.await
            .map_err(|_| "the sampler thread has stopped".to_string())?
    }

    /// Queues `f` without waiting for it: jobs run in the order queued, so
    /// notes posted one after another reach the sampler in order.
    pub fn post(&self, f: impl FnOnce(&mut Session) + Send + 'static) {
        let _ = self.jobs.send(Box::new(f));
    }

    /// Runs `f` with the connected sampler, or fails if there is none.
    pub async fn with<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Device) -> s5k::Result<R> + Send + 'static,
    ) -> CmdResult<R> {
        self.call(move |session| f(session.device()?).map_err(|e| e.to_string()))
            .await
    }
}

/// The multi the sampler plays: the current one, in Multi play mode
/// (`s5k::Sampler::current_multi_name`).
fn playing_multi(device: &mut Device) -> s5k::Result<Option<String>> {
    if device.play_mode()? != 0 {
        return Ok(None);
    }
    device.current_multi_name()
}

impl Session {
    pub fn device(&mut self) -> CmdResult<&mut Device> {
        self.device.as_mut().ok_or_else(|| "not connected".to_string())
    }
}

fn run(rx: mpsc::Receiver<Job>, on_event: impl Fn(Event)) {
    let mut session = Session::default();
    // Keep-alives go out between jobs, never inside one, so a transfer is
    // not interrupted between its steps: after 200 ms without traffic, or
    // every 200 ms while jobs keep coming (the meters and the front panel
    // poll faster than that), as ak.Sys does, so the voice counts keep
    // coming.
    let mut last_traffic = Instant::now();
    let mut last_beat = Instant::now();
    let mut failures = 0;
    let mut last_check: Option<Instant> = None;
    loop {
        let wait = KEEP_ALIVE.saturating_sub(last_traffic.elapsed());
        match rx.recv_timeout(wait) {
            Ok(job) => {
                job(&mut session);
                last_traffic = Instant::now();
                if last_beat.elapsed() < KEEP_ALIVE {
                    continue;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        last_traffic = Instant::now();
        last_beat = last_traffic;
        let Some(device) = session.device.as_mut() else {
            failures = 0;
            last_check = None;
            session.activity = Activity::default();
            continue;
        };
        let before = session.activity.clone();
        match device.keep_alive() {
            Ok(beat) => {
                failures = 0;
                if beat.memory_changed {
                    // A rename may be of the playing multi.
                    session.recheck_playing = true;
                    on_event(Event::MemoryChanged);
                }
                session.activity.voices = beat.part_voices.map(|v| v.to_vec()).unwrap_or_default();
            }
            Err(e) => {
                failures += 1;
                if failures >= MAX_FAILURES {
                    session.device = None;
                    session.disk_at = None;
                    session.activity = Activity::default();
                    failures = 0;
                    last_check = None;
                    on_event(Event::Lost(format!("lost the sampler: {e}")));
                }
                continue;
            }
        }
        let due = last_check.is_none_or(|t| t.elapsed() >= PLAYING_CHECK);
        if (due || std::mem::take(&mut session.recheck_playing))
            && let Some(device) = session.device.as_mut()
        {
            last_check = Some(Instant::now());
            // A failed check leaves the last answer; keep-alives report a
            // lost connection.
            if let Ok(playing) = playing_multi(device) {
                session.activity.playing = playing;
            }
        }
        if session.activity != before {
            on_event(Event::Activity(session.activity.clone()));
        }
    }
}
