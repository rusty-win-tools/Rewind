use crate::history::{Catalog, Listing, Monitor, Plan, Preview, Row, Vault};
use anyhow::{Context as _, Result, ensure};
use pulse_ui::egui;
use std::{
    collections::{BTreeSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub enum Job {
    Reload,
    Track(Vec<PathBuf>),
    Forget(PathBuf),
    Pin(u64),
    Arm(Option<Duration>),
    Capture(PathBuf, String),
    Scheduled,
    Compare(u64, Option<u64>),
    Search(PathBuf, String),
    Preview(Row, Option<u64>),
    Verify(u64),
    Recover(PathBuf, u64, BTreeSet<String>),
    Plan(usize, u32),
    Prune(Plan),
}

impl Job {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Reload => "Opening history",
            Self::Track(_) | Self::Forget(_) | Self::Arm(_) | Self::Pin(_) => {
                "Updating preferences"
            }
            Self::Scheduled | Self::Capture(..) => "Saving and verifying files",
            Self::Compare(..) => "Comparing snapshots",
            Self::Search(..) => "Searching versions",
            Self::Preview(..) | Self::Verify(..) => "Checking SHA-256",
            Self::Recover(..) => "Recovering and verifying",
            Self::Plan(..) => "Measuring history",
            Self::Prune(_) => "Checking and applying retention",
        }
    }
}

pub enum Done {
    Loaded,
    Tracked(PathBuf),
    Captured(u64),
    Message(String),
    Compared(u64, Option<u64>, Listing),
    Searched(PathBuf, String, Listing),
    Previewed(Row, Preview),
    Recovered(PathBuf),
    Planned(Plan),
    Pruned(usize),
}

pub enum Event {
    Started(&'static str, Monitor),
    Finished {
        catalog: Option<Catalog>,
        timer: Option<(Duration, Instant)>,
        result: Box<Result<Done>>,
    },
}

struct Worker {
    dir: PathBuf,
    vault: Option<Vault>,
    timer: Option<(Duration, Instant)>,
}

impl Worker {
    fn run(&mut self, job: Job, m: &Monitor) -> Result<Done> {
        if matches!(job, Job::Reload) {
            self.timer = None;
            self.vault = Some(Vault::load(&self.dir)?);
            return Ok(Done::Loaded);
        }
        let v = self.vault.as_mut().context("Reload history first")?;
        match job {
            Job::Reload => unreachable!(),
            Job::Track(folders) => {
                ensure!(
                    self.timer.is_none(),
                    "Pause the schedule before changing sources"
                );
                Ok(Done::Tracked(v.track(folders)?))
            }
            Job::Forget(path) => {
                ensure!(
                    self.timer.is_none(),
                    "Pause the schedule before changing sources"
                );
                v.forget(&path)?;
                Ok(Done::Message(
                    "No longer tracked. Past snapshots are still available.".into(),
                ))
            }
            Job::Pin(id) => {
                v.pin(id)?;
                Ok(Done::Message(
                    if v.catalog.get(id)?.pinned {
                        "Protected from cleanup"
                    } else {
                        "Protection removed"
                    }
                    .into(),
                ))
            }
            Job::Arm(interval) => {
                ensure!(
                    interval.is_none() || !v.catalog.folders.is_empty(),
                    "Track at least one folder"
                );
                self.timer = interval.map(|d| (d, Instant::now() + d));
                Ok(Done::Message(
                    if interval.is_some() {
                        "Schedule armed until you close Rewind"
                    } else {
                        "Schedule paused"
                    }
                    .into(),
                ))
            }
            Job::Scheduled => {
                let mut saved = 0;
                let mut problems = vec![];
                for folder in v.catalog.folders.clone() {
                    if m.cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    match v.capture(&folder, "Scheduled".into(), m) {
                        Ok(_) => saved += 1,
                        Err(e) => problems.push(format!("{}: {e:#}", folder.display())),
                    }
                }
                if let Some((d, next)) = self.timer.as_mut() {
                    *next = Instant::now() + *d;
                }
                ensure!(
                    problems.is_empty() && saved == v.catalog.folders.len(),
                    "Schedule: saved {saved} of {} folders. {}",
                    v.catalog.folders.len(),
                    problems.join("\n")
                );
                Ok(Done::Message(format!("Schedule: saved {saved} folders")))
            }
            Job::Capture(folder, note) => Ok(Done::Captured(v.capture(&folder, note, m)?)),
            Job::Compare(id, base) => Ok(Done::Compared(id, base, v.compare(id, base, m)?)),
            Job::Search(path, query) => {
                let list = v.search(&path, &query, m)?;
                Ok(Done::Searched(path, query, list))
            }
            Job::Preview(row, base) => {
                let preview = v.preview(&row, base, m)?;
                Ok(Done::Previewed(row, preview))
            }
            Job::Verify(id) => Ok(Done::Message(format!(
                "Snapshot verified · {} files passed SHA-256",
                v.verify_all(id, m)?
            ))),
            Job::Recover(parent, id, selected) => {
                Ok(Done::Recovered(v.recover(&parent, id, &selected, m)?))
            }
            Job::Plan(keep, days) => Ok(Done::Planned(v.plan(keep, days, m)?)),
            Job::Prune(plan) => Ok(Done::Pruned(v.prune(&plan, m)?)),
        }
    }
}

pub struct Engine {
    tx: mpsc::SyncSender<Option<Job>>,
    events: Arc<Mutex<VecDeque<(bool, Event)>>>,
    stop: Arc<AtomicBool>,
    closing: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl Engine {
    pub fn start(dir: PathBuf, ctx: egui::Context) -> Result<Self> {
        let (tx, queue) = mpsc::sync_channel(2);
        let events = Arc::new(Mutex::new(VecDeque::new()));
        let inbox = events.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let closing = Arc::new(AtomicBool::new(false));
        let shutdown = closing.clone();
        let cancel = stop.clone();
        let join = thread::Builder::new()
            .name("Rewind archive".into())
            .spawn(move || {
                let mut worker = Worker {
                    dir,
                    vault: None,
                    timer: None,
                };
                let post = |timer: bool, event| {
                    let mut pending = inbox.lock().unwrap();
                    if timer {
                        // Minimized windows need only the latest scheduled status and catalog.
                        pending.retain(|(automatic, _)| !*automatic);
                    }
                    pending.push_back((timer, event));
                    drop(pending);
                    ctx.request_repaint();
                };
                loop {
                    let job = match worker.timer {
                        Some((_, next)) => match queue
                            .recv_timeout(next.saturating_duration_since(Instant::now()))
                        {
                            Ok(job) => job,
                            Err(mpsc::RecvTimeoutError::Timeout) => Some(Job::Scheduled),
                            Err(_) => break,
                        },
                        None => queue.recv().ok().flatten(),
                    };
                    let Some(job) = job else { break };
                    cancel.store(false, Ordering::SeqCst);
                    if shutdown.load(Ordering::SeqCst) {
                        break;
                    }
                    let m = Monitor {
                        cancel: cancel.clone(),
                        ..Default::default()
                    };
                    let automatic = matches!(job, Job::Scheduled);
                    post(automatic, Event::Started(job.name(), m.clone()));
                    let result = worker.run(job, &m);
                    let event = Event::Finished {
                        catalog: worker.vault.as_ref().map(|v| v.catalog.clone()),
                        timer: worker.timer,
                        result: Box::new(result),
                    };
                    post(automatic, event);
                }
            })?;
        tx.send(Some(Job::Reload))?;
        Ok(Self {
            tx,
            events,
            stop,
            closing,
            join: Some(join),
        })
    }

    pub fn submit(&self, job: Job) -> bool {
        self.tx.try_send(Some(job)).is_ok()
    }

    pub fn poll(&self) -> Result<Option<Event>> {
        if let Some((_, event)) = self.events.lock().unwrap().pop_front() {
            return Ok(Some(event));
        }
        ensure!(
            self.join
                .as_ref()
                .is_some_and(|worker| !worker.is_finished()),
            "Archive worker stopped. Reopen Rewind to retry."
        );
        Ok(None)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::SeqCst);
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.tx.send(None);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn armed_timer_runs_even_without_ui_frames_and_pauses() {
        let dir = crate::fixture();
        let app = dir.path().join("app");
        let source = dir.path().join("source");
        std::fs::create_dir(&app).unwrap();
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("project"), b"scheduled").unwrap();
        let engine = Engine::start(app, egui::Context::default()).unwrap();
        let finish = || {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(Event::Finished {
                    catalog, result, ..
                }) = engine.poll().unwrap()
                {
                    result.unwrap();
                    break catalog.unwrap();
                }
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(5));
            }
        };
        finish();
        assert!(engine.submit(Job::Track(vec![source])));
        finish();
        assert!(engine.submit(Job::Arm(Some(Duration::from_millis(75)))));
        finish();
        let after = finish();
        assert_eq!(after.snapshots[0].files, 1);
        assert!(engine.submit(Job::Arm(None)));
        finish();
        thread::sleep(Duration::from_millis(150));
        assert!(engine.poll().unwrap().is_none());
    }
}
