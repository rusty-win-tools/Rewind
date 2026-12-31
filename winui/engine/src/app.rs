use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rusty_rewind_engine::history::{Listing, Monitor, Plan as Retention, Row, Vault};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    thread::{self, JoinHandle},
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Catalog,
    Track {
        folders: Vec<PathBuf>,
    },
    Scheduled {
        folders: Vec<PathBuf>,
    },
    Forget {
        folder: PathBuf,
    },
    Pin {
        id: u64,
        pinned: bool,
    },
    Capture {
        folder: PathBuf,
        note: String,
    },
    Compare {
        id: u64,
        base: Option<u64>,
    },
    Search {
        folder: PathBuf,
        query: String,
    },
    Rows {
        token: u64,
        page: usize,
        filter: String,
        status: String,
    },
    SelectShown {
        token: u64,
        id: u64,
        filter: String,
        status: String,
    },
    Selection {
        token: u64,
        indices: Vec<usize>,
        page: usize,
    },
    Preview {
        token: u64,
        index: usize,
    },
    Recover {
        token: u64,
        ticket: u64,
        destination: PathBuf,
        confirmed: bool,
    },
    Reveal,
    Verify {
        id: u64,
    },
    Plan {
        keep: usize,
        days: u32,
    },
    Prune {
        ticket: u64,
        confirmed: bool,
    },
    Poll,
    Cancel,
}

enum Output {
    Results(Listing, Option<u64>),
    Measured(Retention, Value),
    Recovered(PathBuf),
    Data(Value),
}

enum Prepared {
    Preview(Row, Option<u64>),
    Recovery(u64, BTreeSet<String>),
    Cleanup(Retention),
    None,
}

#[derive(Default)]
pub struct Engine {
    job: Option<(Monitor, JoinHandle<Result<Output>>)>,
    listing: Listing,
    base: Option<u64>,
    token: u64,
    plan: Option<Retention>,
    ticket: u64,
    recovery_ticket: u64,
    recovery: Option<Vec<usize>>,
    recovered: Option<PathBuf>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some((monitor, job)) = self.job.take() {
            monitor.cancel.store(true, Ordering::Relaxed);
            let _ = job.join();
        }
    }
}

fn catalog(v: &Vault) -> Value {
    let dates: Vec<_> = v
        .catalog
        .snapshots
        .iter()
        .rev()
        .map(|s| {
            json!({
                "id":s.id, "folder":s.folder, "label":s.label, "files":s.files,
                "bytes":s.logical, "added":s.added, "pinned":s.pinned
            })
        })
        .collect();
    json!({"tracked":v.catalog.folders, "roots":v.catalog.roots(), "dates":dates})
}

fn run(profile: &Path, command: Request, selection: Prepared, m: &Monitor) -> Result<Output> {
    use Request::*;
    let mut vault = Vault::load(profile)?;
    let value = match command {
        Catalog => catalog(&vault),
        Track { folders } => {
            ensure!(
                (1..=64).contains(&folders.len()),
                "Choose up to 64 folders."
            );
            json!({"folder":vault.track(folders)?})
        }
        Scheduled { folders } => {
            ensure!(
                !folders.is_empty() && folders == vault.catalog.folders,
                "The set of tracked folders changed. Review and arm a new schedule."
            );
            let mut saved = 0;
            let mut problems = vec![];
            for folder in &folders {
                if m.cancel.load(Ordering::Relaxed) {
                    break;
                }
                match vault.capture(folder, "Scheduled".into(), m) {
                    Ok(_) => saved += 1,
                    Err(e) => problems.push(format!("{}: {e:#}", folder.display())),
                }
            }
            json!({"saved":saved, "total":folders.len(), "problems":problems})
        }
        Forget { folder } => {
            ensure!(
                vault.catalog.folders.contains(&folder),
                "Folder is no longer tracked."
            );
            vault.forget(&folder)?;
            json!({})
        }
        Pin { id, pinned } => {
            if vault.catalog.get(id)?.pinned != pinned {
                vault.pin(id)?;
            }
            json!({"pinned":vault.catalog.get(id)?.pinned})
        }
        Capture { folder, note } => {
            let id = vault.capture(&folder, note, m)?;
            json!({"id":id, "files":vault.catalog.get(id)?.files})
        }
        Verify { id } => json!({"verified":vault.verify_all(id, m)?}),
        Compare { id, base } => {
            ensure!(Some(id) != base, "Choose two different dates.");
            return Ok(Output::Results(vault.compare(id, base, m)?, base));
        }
        Search { folder, query } => {
            return Ok(Output::Results(vault.search(&folder, &query, m)?, None));
        }
        Preview { .. } => {
            let Prepared::Preview(row, base) = selection else {
                bail!("Choose a saved file.")
            };
            let preview = vault.preview(&row, base, m)?;
            json!({
                "text":preview.text, "diff":preview.diff, "truncated":preview.truncated,
                "hash":row.entry.hash,
                "image":preview.image.map(|img| json!({
                    "width":img.width, "height":img.height, "pixels":STANDARD.encode(&img.bgra)
                }))
            })
        }
        Recover { destination, .. } => {
            let Prepared::Recovery(id, names) = selection else {
                bail!("Review your selection first.")
            };
            return Ok(Output::Recovered(vault.recover(
                &destination,
                id,
                &names,
                m,
            )?));
        }
        Plan { keep, days } => {
            ensure!(
                (1..=100000).contains(&keep) && days <= 36500,
                "Check the retention range."
            );
            let plan = vault.plan(keep, days, m)?;
            let expired: BTreeSet<_> = plan.expired.iter().copied().collect();
            let dates: Vec<_> = vault
                .catalog
                .snapshots
                .iter()
                .rev()
                .filter(|s| expired.contains(&s.id))
                .map(|s| json!({"id":s.id,"folder":s.folder,"label":s.label,"files":s.files}))
                .collect();
            let summary = json!({"expired":dates, "logical":plan.logical, "disk":plan.disk, "reclaim":plan.reclaim,
                "history":profile.join("history")});
            return Ok(Output::Measured(plan, summary));
        }
        Prune { .. } => {
            let Prepared::Cleanup(plan) = selection else {
                bail!("Measure storage again.")
            };
            json!({"removed":vault.prune(&plan, m)?})
        }
        _ => bail!("Invalid archive request."),
    };
    Ok(Output::Data(value))
}

impl Engine {
    fn poll(&mut self) -> Result<Value> {
        let (monitor, job) = self.job.as_ref().context("No active archive task.")?;
        if !job.is_finished() {
            let p = monitor.progress.lock().unwrap();
            return Ok(
                json!({"busy":true, "file":p.file, "done":p.done, "total":p.total, "bytes":p.bytes}),
            );
        }
        let (_, job) = self.job.take().unwrap();
        let data = match job
            .join()
            .map_err(|_| anyhow::anyhow!("Archive task stopped."))??
        {
            Output::Data(data) => data,
            Output::Recovered(path) => {
                self.recovered = Some(path);
                json!({"path":self.recovered})
            }
            Output::Measured(plan, mut data) => {
                self.plan = Some(plan);
                self.ticket += 1;
                data["ticket"] = json!(self.ticket);
                data
            }
            Output::Results(listing, base) => {
                self.listing = listing;
                self.base = base;
                self.token += 1;
                self.recovery = None;
                json!({"token":self.token})
            }
        };
        Ok(json!({"busy":false, "data":data}))
    }

    fn matching(&self, filter: &str, status: &str) -> Vec<(usize, &Row)> {
        let filter = filter.trim().to_lowercase();
        self.listing
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                (match status {
                    "" => true,
                    "Changes" => row.status.text() != "Unchanged",
                    "Older" => row.status.text() != "Latest",
                    _ => status == row.status.text(),
                }) && (filter.is_empty() || row.entry.path.to_lowercase().contains(&filter))
            })
            .collect()
    }

    fn rows(&self, page: usize, filter: &str, status: &str) -> Value {
        const PAGE: usize = 40;
        let matches = self.matching(filter, status);
        let page = page.min(matches.len().saturating_sub(1) / PAGE);
        let entries: Vec<_> = matches.iter().skip(page * PAGE).take(PAGE).map(|(i, row)| json!({
            "index":i, "id":row.id, "name":row.entry.path, "dir":row.entry.dir(),
            "bytes":row.entry.bytes, "change":row.status.text(), "modified":row.entry.modified,"hash":row.entry.hash
        })).collect();
        json!({"entries":entries, "page":page, "count":matches.len(), "truncated":self.listing.truncated,
            "more":(page+1)*PAGE < matches.len()})
    }

    fn selection(&self, token: u64, indices: &[usize]) -> Result<(u64, BTreeSet<String>)> {
        ensure!(token > 0 && token == self.token, "Refresh the timeline.");
        ensure!(
            (1..=150_000).contains(&indices.len()),
            "Choose entries from a single snapshot."
        );
        let mut version = None;
        let mut paths = BTreeSet::new();
        for &index in indices {
            let row = self
                .listing
                .rows
                .get(index)
                .context("Invalid recovery selection.")?;
            ensure!(
                row.id == *version.get_or_insert(row.id) && paths.insert(row.entry.path.clone()),
                "Choose distinct entries from one snapshot."
            );
        }
        Ok((
            version.context("Select at least one file or folder.")?,
            paths,
        ))
    }

    fn take_plan(&mut self, ticket: u64, confirmed: bool) -> Result<Retention> {
        let plan = self
            .plan
            .take()
            .context("Measure storage before cleanup.")?;
        ensure!(
            ticket == self.ticket && confirmed && (!plan.expired.is_empty() || plan.reclaim > 0),
            "Review a current storage estimate before confirming cleanup."
        );
        Ok(plan)
    }

    fn take_recovery(&mut self, token: u64, ticket: u64, confirmed: bool) -> Result<Prepared> {
        let indices = self
            .recovery
            .take()
            .context("Review the selection again.")?;
        ensure!(
            confirmed && ticket == self.recovery_ticket,
            "Confirm the latest recovery selection."
        );
        let (id, paths) = self.selection(token, &indices)?;
        Ok(Prepared::Recovery(id, paths))
    }

    pub fn handle(&mut self, request: &Value) -> Result<Value> {
        use Request::*;
        let command: Request = serde_json::from_value(request.clone())?;
        match command {
            Poll => return self.poll(),
            Cancel => {
                if let Some((m, _)) = &self.job {
                    m.cancel.store(true, Ordering::Relaxed);
                }
                return Ok(json!({}));
            }
            _ => ensure!(self.job.is_none(), "Finish the current operation first."),
        }
        let selection = match &command {
            Reveal => {
                let path = self
                    .recovered
                    .as_deref()
                    .context("Recover a selection first.")?;
                let _pins = rusty_rewind_engine::check_folder(path)?;
                return Ok(json!({"path":path}));
            }
            Rows {
                token,
                page,
                filter,
                status,
            } => {
                ensure!(*token == self.token && *token > 0, "Refresh the timeline.");
                return Ok(self.rows(*page, filter, status));
            }
            SelectShown {
                token,
                id,
                filter,
                status,
            } => {
                ensure!(*token == self.token && *token > 0, "Refresh the timeline.");
                let rows = self.matching(filter, status);
                let chosen = if rows.iter().any(|(_, r)| r.id == *id) {
                    *id
                } else {
                    self.base.context("There are no matching entries.")?
                };
                let indices: Vec<_> = rows
                    .iter()
                    .filter_map(|(i, r)| (r.id == chosen).then_some(*i))
                    .collect();
                ensure!(!indices.is_empty(), "There are no matching entries.");
                return Ok(json!({"id":chosen,"indices":indices}));
            }
            Selection {
                token,
                indices,
                page,
            } => {
                let (id, paths) = self.selection(*token, indices)?;
                const PAGE: usize = 50;
                let page = (*page).min((paths.len() - 1) / PAGE);
                let names: Vec<_> = paths.iter().skip(page * PAGE).take(PAGE).collect();
                self.recovery_ticket += 1;
                self.recovery = Some(indices.clone());
                return Ok(
                    json!({"id":id,"ticket":self.recovery_ticket,"names":names,"page":page,"more":(page+1)*PAGE<paths.len(),"count":paths.len()}),
                );
            }
            Preview { token, index } => {
                ensure!(*token == self.token && *token > 0, "Refresh the timeline.");
                Prepared::Preview(
                    self.listing
                        .rows
                        .get(*index)
                        .context("Select an entry.")?
                        .clone(),
                    self.base,
                )
            }
            Recover {
                token,
                ticket,
                confirmed,
                ..
            } => self.take_recovery(*token, *ticket, *confirmed)?,
            Prune { ticket, confirmed } => Prepared::Cleanup(self.take_plan(*ticket, *confirmed)?),
            Plan { .. }
            | Scheduled { .. }
            | Track { .. }
            | Forget { .. }
            | Capture { .. }
            | Pin { .. } => {
                self.plan = None;
                Prepared::None
            }
            _ => Prepared::None,
        };
        let profile = crate::data_dir()?;
        let monitor = Monitor::default();
        let progress = monitor.clone();
        let worker = thread::Builder::new().spawn(move || {
            use std::os::windows::fs::OpenOptionsExt;
            let _exclusive = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .share_mode(0)
                .open(profile.join("archive.lock"))
                .context("History is unavailable or another window is using it.")?;
            run(&profile, command, selection, &progress)
        })?;
        self.job = Some((monitor, worker));
        Ok(json!({}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusty_rewind_engine::history::{Change, Entry};

    #[test]
    fn tracking_validates_the_whole_batch_before_remembering_any_paths() {
        let fixture = tempfile::Builder::new()
            .prefix("rewind-inputs-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        let profile = fixture.path().join("profile");
        let first = fixture.path().join("first");
        let next = fixture.path().join("second");
        let nested = first.join("subfolder");
        let file = first.join("file.txt");
        for dir in [&profile, &first, &next, &nested] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::write(&file, b"fixture").unwrap();
        let track = |folders| {
            run(
                &profile,
                Request::Track { folders },
                Prepared::None,
                &Monitor::default(),
            )
        };
        for invalid in [file, nested, profile.clone()] {
            assert!(track(vec![first.clone(), invalid]).is_err());
            assert!(Vault::load(&profile).unwrap().catalog.folders.is_empty());
        }
        track(vec![first, next]).unwrap();
        let catalog = Vault::load(&profile).unwrap().catalog;
        assert_eq!(catalog.folders.len(), 2);
        assert!(catalog.snapshots.is_empty());
    }

    #[test]
    fn filtered_pages_refer_to_original_versions_not_visible_indices() {
        let mut engine = Engine::default();
        engine.token = 1;
        for id in 1..=90 {
            engine.listing.rows.push(Row {
                id,
                status: if id % 2 == 0 {
                    Change::Removed
                } else {
                    Change::Current
                },
                entry: Entry {
                    path: format!("files\\entry{id}"),
                    hash: None,
                    modified: None,
                    bytes: 0,
                },
            });
        }
        let rows = engine
            .handle(&json!({"op":"rows","token":1,"page":1,"filter":"FILES","status":"Removed"}))
            .unwrap();
        assert_eq!(rows["count"], 45);
        assert_eq!(rows["entries"][0]["index"], 81);
        assert_eq!(rows["entries"][0]["id"], 82);
        assert!(engine.selection(1, &[0, 1]).is_err());
        assert!(engine.selection(1, &[1, 1]).is_err());
        assert!(engine.selection(2, &[1]).is_err());
        assert_eq!(engine.selection(1, &[81]).unwrap().0, 82);
        assert!(
            engine
                .handle(&json!({"op":"preview","token":2,"index":0}))
                .is_err()
        );
        assert!(
            engine
                .handle(&json!({"op":"preview","token":1,"index":90}))
                .is_err()
        );
    }

    #[test]
    fn scheduled_capture_and_reviewed_removed_file_recovery_are_bound_to_one_date() {
        let fixture = tempfile::Builder::new()
            .prefix("rewind-schedule-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        let profile = fixture.path().join("profile");
        let source = fixture.path().join("source");
        let destination = fixture.path().join("copies");
        for dir in [&profile, &source, &destination] {
            std::fs::create_dir(dir).unwrap();
        }
        let mut vault = Vault::load(&profile).unwrap();
        let source = vault.track(vec![source]).unwrap();
        std::fs::write(source.join("first.txt"), b"saved").unwrap();
        let m = Monitor::default();
        let before = vault.capture(&source, "Before".into(), &m).unwrap();
        drop(vault);
        std::fs::rename(source.join("first.txt"), source.join("second.txt")).unwrap();
        let scheduled = Request::Scheduled {
            folders: vec![source.clone()],
        };
        let Output::Data(result) = run(&profile, scheduled, Prepared::None, &m).unwrap() else {
            panic!("Expected a schedule receipt");
        };
        assert_eq!(result["saved"], 1);
        let vault = Vault::load(&profile).unwrap();
        let after = vault.catalog.snapshots.last().unwrap().id;
        let mut engine = Engine::default();
        engine.listing = vault.compare(after, Some(before), &m).unwrap();
        engine.base = Some(before);
        engine.token = 1;
        let selected = engine
            .handle(&json!({"op":"select_shown","token":1,"id":after,
            "filter":"txt","status":"Removed"}))
            .unwrap();
        assert_eq!(selected["id"], before);
        let review = json!({"op":"selection","token":1,"indices":selected["indices"],"page":0});
        let receipt = engine.handle(&review).unwrap();
        assert_eq!(receipt["names"], json!(["first.txt"]));
        let old = receipt["ticket"].as_u64().unwrap();
        engine.handle(&review).unwrap();
        assert!(engine.take_recovery(1, old, true).is_err());
        let ticket = engine.handle(&review).unwrap()["ticket"].as_u64().unwrap();
        let approved = engine.take_recovery(1, ticket, true).unwrap();
        assert!(engine.take_recovery(1, ticket, true).is_err());
        let recover = Request::Recover {
            token: 1,
            ticket,
            destination,
            confirmed: true,
        };
        let Output::Recovered(path) = run(&profile, recover, approved, &m).unwrap() else {
            panic!("Expected a verified recovery folder");
        };
        assert_eq!(std::fs::read(path.join("first.txt")).unwrap(), b"saved");
        assert!(!path.join("second.txt").exists());
        assert!(!source.join("first.txt").exists());
        engine.recovered = Some(path.clone());
        assert_eq!(
            engine.handle(&json!({"op":"reveal"})).unwrap()["path"],
            json!(path)
        );
        std::fs::rename(path, fixture.path().join("moved")).unwrap();
        assert!(engine.handle(&json!({"op":"reveal"})).is_err());
    }

    #[test]
    fn retention_is_one_use_and_cannot_remove_a_newly_pinned_date() {
        let fixture = tempfile::Builder::new()
            .prefix("rewind-review-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        let profile = fixture.path().join("profile");
        let source = fixture.path().join("source");
        std::fs::create_dir(&profile).unwrap();
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("demo.txt"), b"fixture").unwrap();
        let mut vault = Vault::load(&profile).unwrap();
        let source = vault.track(vec![source]).unwrap();
        let m = Monitor::default();
        let first = vault.capture(&source, "First".into(), &m).unwrap();
        vault.capture(&source, "Second".into(), &m).unwrap();
        let mut engine = Engine::default();
        engine.ticket = 4;
        engine.plan = Some(vault.plan(1, 0, &m).unwrap());
        assert!(engine.take_plan(4, false).is_err());
        engine.plan = Some(vault.plan(1, 0, &m).unwrap());
        let plan = engine.take_plan(4, true).unwrap();
        assert!(engine.take_plan(4, true).is_err());
        vault.pin(first).unwrap();
        assert!(vault.prune(&plan, &m).is_err());
        assert_eq!(vault.catalog.snapshots.len(), 2);
        drop(vault);
        run(
            &profile,
            Request::Pin {
                id: first,
                pinned: true,
            },
            Prepared::None,
            &m,
        )
        .unwrap();
        assert!(
            Vault::load(&profile)
                .unwrap()
                .catalog
                .get(first)
                .unwrap()
                .pinned
        );
        assert!(
            run(
                &profile,
                Request::Scheduled { folders: vec![] },
                Prepared::None,
                &m
            )
            .is_err()
        );
    }

    #[test]
    fn transparent_thumbnails_are_premultiplied_for_winui() {
        let tile = rusty_rewind_engine::bitmap::ColorImage::from_rgba_unmultiplied(
            [2, 1],
            &[255, 64, 0, 128, 100, 150, 80, 0],
        );
        assert_eq!(tile.bgra, [0, 32, 128, 128, 0, 0, 0, 0]);
    }
}
