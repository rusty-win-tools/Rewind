#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod engine;
mod guard;
mod history;

use chrono::{Local, TimeZone};
use engine::{Done, Engine, Event, Job};
use history::{Catalog, Change, Listing, Monitor, Plan, Preview, Row, Summary};
use pulse_ui::{self as kit, Shell, eframe, egui::*};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

fn main() {
    kit::run("Rewind", |cc, shell| App::new(&cc.egui_ctx, shell));
}

fn date(id: u64) -> String {
    Local
        .timestamp_millis_opt(id as i64)
        .single()
        .map(|d| d.format("%d %b %Y  %H:%M:%S").to_string())
        .unwrap_or_else(|| "Unknown date".into())
}

fn short(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn label(s: &Summary) -> String {
    let mut name = date(s.id);
    if s.pinned {
        name.push_str("   ·   Pinned");
    }
    if !s.label.is_empty() {
        name.push_str(&format!("   ·   {}", s.label));
    }
    name
}

enum Dialog {
    Track(Vec<PathBuf>),
    Arm,
    Stop(PathBuf),
    Inspect(Row, Preview, bool, Option<TextureHandle>),
    Recover(PathBuf),
    Prune,
}

#[derive(Default)]
struct Browser {
    source: PathBuf,
    diff: Option<(u64, Option<u64>)>,
    searched: String,
    list: Listing,
    filter: String,
    status: usize,
    version: Option<u64>,
    selected: BTreeSet<String>,
}

impl Browser {
    fn clear(&mut self) {
        self.selected.clear();
        self.version = None;
    }
    fn matches(&self, row: &Row, filter: &mut kit::TextFilter) -> bool {
        filter.matches(&row.entry.path)
            && match self.status {
                1 => row.status != Change::Same && row.status != Change::Current,
                2 => row.status == Change::Removed,
                3 => row.status == Change::Changed || row.status == Change::Prior,
                4 => row.status == Change::Added || row.status == Change::Current,
                _ => true,
            }
    }
}

struct App {
    shell: Shell,
    engine: Option<Engine>,
    active: Option<(&'static str, Option<Monitor>)>,
    error: Option<String>,
    ready: bool,
    job: Option<Job>,
    dialog: Option<Dialog>,
    page: usize,
    catalog: Catalog,
    folder: PathBuf,
    note: String,
    minutes: u64,
    timer: Option<(Duration, Instant)>,
    timeline_filter: String,
    query: String,
    browser: Browser,
    keep: usize,
    days: u32,
    plan: Option<Plan>,
    recovered: Option<PathBuf>,
}

impl App {
    fn new(ctx: &Context, shell: Shell) -> Self {
        let worker = Engine::start(shell.dir.clone(), ctx.clone());
        let error = worker.as_ref().err().map(|e| e.to_string());
        let active = worker.is_ok().then_some(("Opening history", None));
        Self {
            shell,
            engine: worker.ok(),
            active,
            error,
            ready: false,
            job: None,
            dialog: None,
            page: 0,
            catalog: Catalog::default(),
            folder: PathBuf::new(),
            note: String::new(),
            minutes: 60,
            timer: None,
            timeline_filter: String::new(),
            query: String::new(),
            browser: Browser::default(),
            keep: 10,
            days: 30,
            plan: None,
            recovered: None,
        }
    }

    fn receive(&mut self) {
        while let Some(engine) = &self.engine {
            match engine.poll() {
                Ok(Some(Event::Started(name, monitor))) => {
                    self.active = Some((name, Some(monitor)))
                }
                Ok(Some(Event::Finished {
                    catalog,
                    timer,
                    result,
                })) => {
                    self.active = None;
                    self.timer = timer;
                    if let Some(c) = catalog {
                        self.ready = true;
                        if self.catalog.snapshots.len() != c.snapshots.len()
                            && self.browser.diff.is_none()
                        {
                            self.browser = Browser::default();
                        }
                        if self.catalog.snapshots.len() != c.snapshots.len()
                            || self
                                .catalog
                                .snapshots
                                .iter()
                                .zip(&c.snapshots)
                                .any(|(a, b)| a.pinned != b.pinned)
                        {
                            self.plan = None;
                        }
                        self.catalog = c;
                        if !self.catalog.roots().contains(self.folder.as_path()) {
                            self.folder = self
                                .catalog
                                .folders
                                .first()
                                .cloned()
                                .or_else(|| self.catalog.snapshots.last().map(|s| s.folder.clone()))
                                .unwrap_or_default();
                        }
                        if let Some((id, base)) = self.browser.diff
                            && (self.catalog.get(id).is_err()
                                || base.is_some_and(|b| self.catalog.get(b).is_err()))
                        {
                            self.browser = Browser::default();
                        }
                    }
                    match *result {
                        Err(e) => self.error = Some(format!("{e:#}")),
                        Ok(done) => self.complete(done),
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    self.active = None;
                    self.error = Some(e.to_string());
                    self.ready = false;
                    self.engine = None;
                }
            }
        }
    }

    fn complete(&mut self, done: Done) {
        match done {
            Done::Loaded => {}
            Done::Tracked(p) => {
                self.folder = p;
                self.page = 0;
                self.shell.notice("Ready to take your first snapshot");
            }
            Done::Captured(id) => {
                self.note.clear();
                self.timeline_filter.clear();
                self.page = 1;
                self.shell.notice(format!("Snapshot saved · {}", date(id)));
            }
            Done::Compared(id, base, listing) => {
                if let Ok(s) = self.catalog.get(id) {
                    self.folder = s.folder.clone();
                    self.browser = Browser {
                        source: self.folder.clone(),
                        diff: Some((id, base)),
                        list: listing,
                        ..Default::default()
                    };
                    self.page = 2;
                }
            }
            Done::Searched(source, searched, list) => {
                self.browser = Browser {
                    source,
                    searched,
                    list,
                    ..Default::default()
                };
                self.page = 3;
            }
            Done::Previewed(row, preview) => {
                self.dialog = Some(Dialog::Inspect(row, preview, false, None))
            }
            Done::Recovered(path) => {
                self.recovered = Some(path);
                self.browser.clear();
            }
            Done::Message(text) => self.shell.notice(text),
            Done::Planned(plan) => self.plan = Some(plan),
            Done::Pruned(n) => {
                self.plan = None;
                self.browser = Browser::default();
                self.shell
                    .notice(format!("Removed {n} snapshots and reclaimed unused data"));
                self.job = Some(Job::Plan(self.keep, self.days));
            }
        }
    }

    fn pick(&mut self) {
        if let Some(paths) = rfd::FileDialog::new()
            .set_title("Track local folders")
            .pick_folders()
        {
            self.job = Some(Job::Track(paths));
        }
    }

    fn capture(&mut self) {
        if self.catalog.folders.contains(&self.folder) {
            self.job = Some(Job::Capture(
                self.folder.clone(),
                self.note.trim().to_owned(),
            ));
        } else {
            self.page = 0;
            self.shell.notice("Select a tracked folder first");
        }
    }

    fn sources(&mut self, ui: &mut Ui) {
        let t = self.shell.t;
        kit::header(ui, "Folders", |ui| {
            ui.add_enabled_ui(self.timer.is_none(), |ui| {
                if ui.button("Add folders…").on_hover_text("Ctrl+O").clicked() {
                    self.pick();
                }
            });
        });
        if self.catalog.folders.is_empty() {
            kit::empty(
                ui,
                t,
                "\u{e8b7}",
                "Keep a local history",
                "Drop a folder here or choose Add folders. Take snapshots when you want, or arm the timer while Rewind is open.",
            );
            if !self.catalog.snapshots.is_empty() && ui.button("Browse past snapshots").clicked() {
                self.page = 1;
            }
        } else {
            if !self.catalog.folders.contains(&self.folder) {
                self.folder = self.catalog.folders[0].clone();
            }
            kit::panel(ui, t, |ui| {
                let latest = self
                    .catalog
                    .snapshots
                    .iter()
                    .rev()
                    .find(|s| s.folder == self.folder);
                ui.label(kit::section(short(&self.folder)));
                ui.add(Label::new(kit::small(t, self.folder.display().to_string())).wrap());
                let has_history = latest.is_some();
                if let Some(s) = latest {
                    ui.label(format!(
                        "Last saved   {}   ·   {} files   ·   {}",
                        date(s.id),
                        s.files,
                        kit::bytes(s.logical)
                    ));
                } else {
                    ui.label("Not saved yet");
                }
                ui.horizontal(|ui| {
                    ui.add(
                        TextEdit::singleline(&mut self.note)
                            .hint_text("Optional note, e.g. before final edits")
                            .char_limit(60)
                            .desired_width((ui.available_width() - 205.).max(120.)),
                    );
                    if kit::primary(ui, t, "Take snapshot")
                        .on_hover_text("Ctrl+S")
                        .clicked()
                    {
                        self.capture();
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(has_history, Button::new("View timeline"))
                        .clicked()
                    {
                        self.page = 1;
                    }
                    if ui
                        .add_enabled(self.timer.is_none(), Button::new("Stop tracking…"))
                        .clicked()
                    {
                        self.dialog = Some(Dialog::Stop(self.folder.clone()));
                    }
                });
            });
            if self.catalog.folders.len() > 1 {
                ui.label(kit::section(format!(
                    "Tracked   ·   {}",
                    self.catalog.folders.len()
                )));
                ScrollArea::vertical()
                    .id_salt("sources")
                    .max_height(185.)
                    .show(ui, |ui| {
                        for p in &self.catalog.folders {
                            if kit::item(
                                ui,
                                t,
                                &short(p),
                                &p.display().to_string(),
                                p == &self.folder,
                            )
                            .clicked()
                            {
                                self.folder = p.clone();
                            }
                        }
                    });
            }
        }
        kit::panel(ui, t, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(kit::section("Scheduled snapshots"));
                kit::badge(ui, t, if self.timer.is_some() { "Armed" } else { "Off" });
            });
            if let Some((d, next)) = self.timer {
                ui.label(format!(
                    "All tracked folders every {} minutes. Next in {} min.",
                    d.as_secs() / 60,
                    next.saturating_duration_since(Instant::now())
                        .as_secs()
                        .div_ceil(60)
                ));
                if ui.button("Pause schedule").clicked() {
                    self.job = Some(Job::Arm(None));
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Every");
                    ui.add(
                        DragValue::new(&mut self.minutes)
                            .range(5..=10_080)
                            .suffix(" minutes"),
                    );
                    if ui
                        .add_enabled(
                            !self.catalog.folders.is_empty(),
                            Button::new("Arm schedule…"),
                        )
                        .clicked()
                    {
                        self.dialog = Some(Dialog::Arm);
                    }
                });
            }
            ui.label(kit::small(t, "Runs while open, including minimized. Closing disarms the timer. Pause before changing tracked folders."));
        });
        ui.label(kit::small(t, "All regular files and subfolders are included. A locked file, junction or cloud placeholder stops the snapshot rather than saving an incomplete version."));
    }

    fn choose_source(&mut self, ui: &mut Ui) -> bool {
        let roots = self.catalog.roots();
        if roots.is_empty() {
            kit::empty(
                ui,
                self.shell.t,
                "\u{e81c}",
                "No folders yet",
                "Add a folder and take a snapshot to start a timeline.",
            );
            if ui.button("Go to folders").clicked() {
                self.page = 0;
            }
            return false;
        }
        ComboBox::from_id_salt("source")
            .width(ui.available_width() - 8.)
            .selected_text(self.folder.display().to_string())
            .show_ui(ui, |ui| {
                for p in roots {
                    ui.selectable_value(&mut self.folder, p.to_owned(), p.display().to_string());
                }
            });
        if !self
            .catalog
            .snapshots
            .iter()
            .any(|s| s.folder == self.folder)
        {
            kit::empty(
                ui,
                self.shell.t,
                "\u{e81c}",
                "Nothing saved yet",
                "Take a snapshot of this folder before exploring its history.",
            );
            if ui.button("Take snapshot").clicked() {
                self.capture();
            }
            return false;
        }
        true
    }

    fn timeline(&mut self, ui: &mut Ui) {
        let t = self.shell.t;
        kit::header(ui, "Timeline", |ui| {
            if ui.button("Find versions").clicked() {
                self.page = 3;
            }
        });
        if !self.choose_source(ui) {
            return;
        }
        let all: Vec<_> = self
            .catalog
            .snapshots
            .iter()
            .rev()
            .filter(|s| s.folder == self.folder)
            .collect();
        kit::filter_bar(
            ui,
            t,
            &mut self.timeline_filter,
            "Filter by note or date",
            &format!("{} snapshots", all.len()),
        );
        let mut filter = kit::TextFilter::new(&self.timeline_filter);
        let rows: Vec<_> = all
            .iter()
            .copied()
            .filter(|s| self.timeline_filter.is_empty() || filter.matches(&label(s)))
            .collect();
        if rows.is_empty() {
            ui.label("No matching snapshots. Clear the filter to show all.");
        }
        ScrollArea::vertical()
            .id_salt("snapshots")
            .max_height(ui.available_height().max(280.))
            .show_rows(ui, 74., rows.len(), |ui, range| {
                for i in range {
                    let s = rows[i];
                    ui.push_id(s.id, |ui| {
                        ui.horizontal(|ui| {
                            ui.allocate_ui_with_layout(
                                vec2((ui.available_width() - 216.).max(160.), 64.),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    let detail = format!(
                                        "{} files   ·   {}   ·   +{} new",
                                        s.files,
                                        kit::bytes(s.logical),
                                        kit::bytes(s.added)
                                    );
                                    if kit::item(
                                        ui,
                                        t,
                                        &label(s),
                                        &detail,
                                        self.browser.diff.is_some_and(|v| v.0 == s.id),
                                    )
                                    .on_hover_text(label(s))
                                    .clicked()
                                    {
                                        self.job =
                                            Some(Job::Compare(s.id, self.catalog.previous(s)));
                                    }
                                },
                            );
                            if ui
                                .button(if s.pinned { "Unpin" } else { "Pin" })
                                .on_hover_text("Pinned snapshots survive cleanup")
                                .clicked()
                            {
                                self.job = Some(Job::Pin(s.id));
                            }
                            if ui.button("Verify").clicked() {
                                self.job = Some(Job::Verify(s.id));
                            }
                        });
                    });
                }
            });
    }

    fn files(&mut self, ui: &mut Ui, find: bool) {
        let t = self.shell.t;
        kit::header(
            ui,
            if find {
                "Find versions"
            } else {
                "Compare & recover"
            },
            |ui| {
                if ui.button("Timeline").clicked() {
                    self.page = 1;
                }
            },
        );
        if find {
            if !self.choose_source(ui) {
                return;
            }
            ui.horizontal(|ui| {
                let enter = kit::search(
                    ui,
                    &mut self.query,
                    "File name or path · blank for all",
                    ui.available_width() - 182.,
                )
                .lost_focus()
                    && ui.input(|i| i.key_pressed(Key::Enter));
                if kit::primary(ui, t, "Find versions").clicked() || enter {
                    self.job = Some(Job::Search(self.folder.clone(), self.query.clone()));
                }
            });
            if self.browser.diff.is_some() || self.browser.source != self.folder {
                kit::empty(
                    ui,
                    t,
                    "\u{e721}",
                    "Look back through every snapshot",
                    "Search for a path to see each distinct saved version, including files missing from the latest snapshot.",
                );
                return;
            }
            ui.label(kit::small(t, format!("Results for {}   ·   newest copy of each version. Removed means absent in the latest snapshot.",
                if self.browser.searched.is_empty() { "all files" } else { &self.browser.searched })));
            if self.browser.list.truncated {
                ui.colored_label(
                    t.warning,
                    "Result limit reached. Narrow your search for older versions.",
                );
            }
        } else if let Some((id, base)) = self.browser.diff {
            if let Ok(s) = self.catalog.get(id) {
                ui.label(kit::section(label(s)));
                ui.add(Label::new(kit::small(t, s.folder.display().to_string())).truncate())
                    .on_hover_text(s.folder.display().to_string());
                ui.horizontal(|ui| {
                    ui.label("Compare to");
                    let mut chosen = base;
                    ComboBox::from_id_salt("base")
                        .width(ui.available_width() - 8.)
                        .selected_text(
                            base.and_then(|b| self.catalog.get(b).ok())
                                .map_or_else(|| "No comparison".into(), label),
                        )
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut chosen, None, "No comparison");
                            for other in self
                                .catalog
                                .snapshots
                                .iter()
                                .rev()
                                .filter(|o| o.folder == s.folder && o.id != id)
                            {
                                ui.selectable_value(&mut chosen, Some(other.id), label(other));
                            }
                        });
                    if chosen != base {
                        self.job = Some(Job::Compare(id, chosen));
                    }
                });
                kit::filter_bar(
                    ui,
                    t,
                    &mut self.browser.filter,
                    "Filter files and subfolders",
                    &format!("{} paths", self.browser.list.rows.len()),
                );
            }
        } else {
            kit::empty(
                ui,
                t,
                "\u{e8b7}",
                "Choose a snapshot",
                "Open a date on the timeline to see files and compare changes with an earlier snapshot.",
            );
            return;
        }
        let b = &mut self.browser;
        let titles = if find {
            ["All", "Older", "Removed", "Earlier", "Latest"]
        } else {
            ["All", "Changes", "Removed", "Changed", "Added"]
        };
        ui.horizontal_wrapped(|ui| {
            for (i, title) in titles.iter().enumerate() {
                ui.selectable_value(&mut b.status, i, *title);
            }
        });
        let mut filter = kit::TextFilter::new(&b.filter);
        let shown: Vec<_> = b
            .list
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| b.matches(r, &mut filter).then_some(i))
            .collect();
        ui.horizontal_wrapped(|ui| {
            if !find
                && ui
                    .add_enabled(!shown.is_empty(), Button::new("Select shown"))
                    .clicked()
            {
                b.clear();
                let id = b.diff.unwrap().0;
                let chosen = if shown.iter().any(|&i| b.list.rows[i].id == id) {
                    id
                } else {
                    b.diff.unwrap().1.unwrap_or(id)
                };
                b.version = Some(chosen);
                for &i in &shown {
                    let row = &b.list.rows[i];
                    if row.id == chosen {
                        b.selected.insert(row.entry.path.clone());
                    }
                }
            }
            if ui
                .add_enabled(!b.selected.is_empty(), Button::new("Clear"))
                .clicked()
            {
                b.clear();
            }
            ui.label(format!(
                "{} selected  ·  {} shown",
                b.selected.len(),
                shown.len()
            ));
            ui.add_enabled_ui(!b.selected.is_empty(), |ui| {
                if kit::primary(ui, t, "Recover to…").clicked()
                    && let Some(path) = rfd::FileDialog::new()
                        .set_title("Choose a separate recovery location")
                        .pick_folder()
                {
                    self.dialog = Some(Dialog::Recover(path));
                }
            });
        });
        if let Some(version) = b.version {
            ui.label(kit::small(t, format!("Recovering from {}. Clear before switching dates. Folders include all saved children.", date(version))));
        } else if !find {
            ui.label(kit::small(t, "Select shown uses one date. Filter to Removed to select files from the comparison snapshot."));
        }
        if shown.is_empty() {
            ui.label("No matching entries. Try another filter or snapshot.");
            return;
        }
        let height = ui.available_height().max(215.);
        ScrollArea::vertical()
            .id_salt("paths")
            .max_height(height)
            .show_rows(ui, 64., shown.len(), |ui, range| {
                let mut dates = HashMap::new();
                for idx in range {
                    let row = &b.list.rows[shown[idx]];
                    ui.push_id((row.id, &row.entry.path), |ui| {
                        ui.horizontal(|ui| {
                            let mut selected =
                                b.version == Some(row.id) && b.selected.contains(&row.entry.path);
                            let can = b.version.is_none_or(|id| id == row.id);
                            if ui
                                .add_enabled(can, Checkbox::without_text(&mut selected))
                                .on_disabled_hover_text(
                                    "Clear the current selection to change date",
                                )
                                .changed()
                            {
                                if selected {
                                    b.version = Some(row.id);
                                    b.selected.insert(row.entry.path.clone());
                                } else {
                                    b.selected.remove(&row.entry.path);
                                    if b.selected.is_empty() {
                                        b.version = None;
                                    }
                                }
                            }
                            let size = if row.entry.dir() {
                                "Folder".to_owned()
                            } else {
                                kit::bytes(row.entry.bytes)
                            };
                            let detail = format!(
                                "{}   ·   {}   ·   {}",
                                row.status.text(),
                                size,
                                dates.entry(row.id).or_insert_with(|| date(row.id))
                            );
                            let item = kit::item(ui, t, &row.entry.path, &detail, selected)
                                .on_hover_text(format!(
                                    "{}\n{}",
                                    row.entry.path,
                                    if row.entry.dir() {
                                        "Select folder"
                                    } else {
                                        "Preview & verify"
                                    }
                                ));
                            if item.clicked() {
                                if !row.entry.dir() {
                                    self.job =
                                        Some(Job::Preview(row.clone(), b.diff.and_then(|x| x.1)));
                                } else if can && !selected {
                                    b.version = Some(row.id);
                                    b.selected.insert(row.entry.path.clone());
                                }
                            }
                        });
                    });
                }
            });
    }

    fn storage(&mut self, ui: &mut Ui) {
        let t = self.shell.t;
        kit::header(ui, "History storage", |ui| {
            if kit::primary(ui, t, "Measure & review").clicked() {
                self.job = Some(Job::Plan(self.keep, self.days));
            }
        });
        kit::panel(ui, t, |ui| {
            ui.label(kit::section(format!(
                "{} snapshots",
                self.catalog.snapshots.len()
            )));
            ui.add(
                Label::new(kit::small(
                    t,
                    self.shell.dir.join("history").display().to_string(),
                ))
                .wrap(),
            );
            ui.label("Rewind shares identical content across dates and folders. Cleanup never runs automatically.");
            ui.horizontal_wrapped(|ui| {
                ui.label("Keep latest");
                if ui
                    .add(DragValue::new(&mut self.keep).range(1..=100_000))
                    .changed()
                {
                    self.plan = None;
                }
                ui.label("per folder, plus the last");
                if ui
                    .add(
                        DragValue::new(&mut self.days)
                            .range(0..=36_500)
                            .suffix(" days"),
                    )
                    .changed()
                {
                    self.plan = None;
                }
            });
            ui.label(kit::small(t, "0 days uses count only. Pinned snapshots are always kept, even for folders no longer tracked."));
        });
        if let Some(p) = &self.plan {
            kit::panel(ui, t, |ui| {
                kit::property(ui, t, "Content + manifests", &kit::bytes(p.disk));
                kit::property(ui, t, "Before deduplication", &kit::bytes(p.logical));
                kit::property(ui, t, "Reclaimable", &kit::bytes(p.reclaim));
                if p.disk > 0 {
                    kit::meter(ui, t, 1. - p.reclaim as f32 / p.disk as f32, t.accent);
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("{} snapshots to remove", p.expired.len()));
                    if ui
                        .add_enabled(
                            !p.expired.is_empty() || p.reclaim > 0,
                            Button::new("Review cleanup…"),
                        )
                        .clicked()
                    {
                        self.dialog = Some(Dialog::Prune);
                    }
                });
            });
            if !p.expired.is_empty() {
                ui.label(kit::section("Will be removed"));
                ScrollArea::vertical()
                    .id_salt("expires")
                    .max_height(280.)
                    .show_rows(ui, 62., p.expired.len(), |ui, range| {
                        for i in range {
                            if let Ok(s) = self.catalog.get(p.expired[i]) {
                                kit::item(ui, t, &label(s), &s.folder.display().to_string(), false);
                            }
                        }
                    });
            }
        } else {
            ui.label(kit::small(t, "Measure to review actual shared data, interrupted captures and affected dates before deciding."));
        }
    }

    fn confirm(&mut self, ctx: &Context) {
        let Some(mut prompt) = self.dialog.take() else {
            return;
        };
        let t = self.shell.t;
        let title = match prompt {
            Dialog::Track(_) => "Add folders to Rewind?",
            Dialog::Arm => "Arm this session?",
            Dialog::Stop(_) => "Stop tracking?",
            Dialog::Inspect(..) => "Verified preview",
            Dialog::Recover(_) => "Recover a new copy?",
            Dialog::Prune => "Permanently remove history?",
        };
        let close = kit::dialog(ctx, t, title, |ui| {
            let action = match &mut prompt {
                Dialog::Track(paths) => {
                    ui.label("Rewind will remember these folder paths. No files are copied until you take a snapshot or arm a schedule.");
                    ScrollArea::vertical()
                        .id_salt("track-paths")
                        .max_height((ctx.content_rect().height() - 290.).clamp(90., 245.))
                        .show(ui, |ui| {
                            for path in paths {
                                ui.add(Label::new(path.display().to_string()).wrap());
                            }
                        });
                    "Add folders"
                }
                Dialog::Arm => {
                    ui.label(format!("Save all {} tracked folders every {} minutes while Rewind is open. New data consumes local disk space.", self.catalog.folders.len(), self.minutes));
                    "Arm schedule"
                }
                Dialog::Stop(path) => {
                    ui.add(Label::new(path.display().to_string()).wrap());
                    ui.label("This does not delete the source or past snapshots.");
                    "Stop tracking"
                }
                Dialog::Inspect(row, preview, diff, texture) => {
                    ui.add(Label::new(&row.entry.path).truncate())
                        .on_hover_text(&row.entry.path);
                    ui.label(kit::small(
                        t,
                        format!("{}   ·   {}", date(row.id), kit::bytes(row.entry.bytes)),
                    ))
                    .on_hover_text(format!(
                        "Modified: {}\nSHA-256: {}",
                        row.entry
                            .modified
                            .map(date)
                            .unwrap_or_else(|| "Unknown".into()),
                        row.entry.hash.as_deref().unwrap_or_default()
                    ));
                    if preview.diff.is_some() {
                        ui.checkbox(diff, "Show line differences");
                    }
                    if preview.truncated {
                        ui.colored_label(
                            t.warning,
                            "Partial preview · recovery includes the entire file",
                        );
                    }
                    let text = if *diff {
                        preview.diff.as_ref().unwrap_or(&preview.text)
                    } else {
                        &preview.text
                    };
                    ScrollArea::both()
                        .max_height((ctx.content_rect().height() - 310.).clamp(110., 410.))
                        .show(ui, |ui| {
                            if let Some(image) = &preview.image {
                                let handle = texture.get_or_insert_with(|| {
                                    ctx.load_texture(
                                        "Recovered preview",
                                        image.clone(),
                                        TextureOptions::LINEAR,
                                    )
                                });
                                ui.image(&*handle);
                            } else {
                                ui.monospace(if text.is_empty() {
                                    "(Empty file)"
                                } else {
                                    text
                                });
                            }
                        });
                    if self.browser.version.is_some_and(|id| id != row.id) {
                        return ui.button("Close").clicked();
                    }
                    "Select for recovery"
                }
                Dialog::Recover(parent) => {
                    let Some(id) = self.browser.version else {
                        return true;
                    };
                    ui.label(format!("{} selected entries from {}. Folders include all children. Files are verified twice and never overwrite originals.", self.browser.selected.len(), date(id)));
                    ScrollArea::vertical()
                        .id_salt("recover-paths")
                        .max_height((ctx.content_rect().height() - 340.).clamp(100., 245.))
                        .show_rows(ui, 22., self.browser.selected.len(), |ui, range| {
                            for path in self
                                .browser
                                .selected
                                .iter()
                                .skip(range.start)
                                .take(range.len())
                            {
                                ui.add(Label::new(path).truncate()).on_hover_text(path);
                            }
                        });
                    ui.label("Create a unique subfolder under:");
                    ui.add(Label::new(parent.display().to_string()).truncate())
                        .on_hover_text(parent.display().to_string());
                    "Recover copies"
                }
                Dialog::Prune => {
                    let Some(p) = &self.plan else {
                        return true;
                    };
                    ui.colored_label(t.danger, format!("Remove {} snapshots and {} of unreferenced data? This cannot be undone.", p.expired.len(), kit::bytes(p.reclaim)));
                    ui.label("Only Rewind history is affected. Sources and recovered copies are untouched.");
                    "Remove history"
                }
            };
            ui.horizontal_wrapped(|ui| {
                if ui.button("Cancel").clicked() {
                    return true;
                }
                if kit::primary(ui, t, action).clicked() {
                    self.job = match &prompt {
                        Dialog::Track(paths) => Some(Job::Track(paths.clone())),
                        Dialog::Arm => Some(Job::Arm(Some(Duration::from_secs(60 * self.minutes)))),
                        Dialog::Stop(path) => Some(Job::Forget(path.clone())),
                        Dialog::Inspect(row, ..) => {
                            self.browser.version = Some(row.id);
                            self.browser.selected.insert(row.entry.path.clone());
                            None
                        }
                        Dialog::Recover(parent) => self.browser.version.map(|id| {
                            Job::Recover(parent.clone(), id, self.browser.selected.clone())
                        }),
                        Dialog::Prune => self.plan.clone().map(Job::Prune),
                    };
                    return true;
                }
                false
            })
            .inner
        });
        if !close {
            self.dialog = Some(prompt);
        }
    }

    fn status(&mut self, ui: &mut Ui) {
        let t = self.shell.t;
        if let Some((name, m)) = &self.active {
            ui.ctx().request_repaint_after(Duration::from_millis(120));
            kit::panel(ui, t, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spinner();
                    ui.label(*name);
                    if let Some(m) = m {
                        let p = m.progress.lock().unwrap().clone();
                        ui.label(kit::small(
                            t,
                            format!("{} checked  ·  {} processed", p.done, kit::bytes(p.bytes)),
                        ));
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape))
                        {
                            m.cancel.store(true, Ordering::Relaxed);
                        }
                    }
                });
                if let Some(m) = m {
                    let p = m.progress.lock().unwrap().clone();
                    if p.total > 0 {
                        kit::meter(ui, t, p.done as f32 / p.total as f32, t.accent);
                    }
                    if !p.file.is_empty() {
                        ui.add(Label::new(kit::small(t, p.file)).truncate());
                    }
                }
            });
        } else if let Some(error) = self.error.clone() {
            kit::panel(ui, t, |ui| {
                ScrollArea::vertical()
                    .id_salt("error")
                    .max_height(100.)
                    .show(ui, |ui| {
                        ui.colored_label(t.danger, error);
                    });
                ui.horizontal(|ui| {
                    if self.ready && ui.button("Dismiss").clicked() {
                        self.error = None;
                    }
                    if !self.ready && self.engine.is_some() && ui.button("Retry").clicked() {
                        self.job = Some(Job::Reload);
                    }
                });
            });
        } else if let Some(path) = self.recovered.clone() {
            kit::panel(ui, t, |ui| {
                ui.add(Label::new(format!("Verified recovery: {}", path.display())).truncate())
                    .on_hover_text(path.display().to_string());
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Show folder").clicked()
                        && let Err(e) = kit::native::reveal(&path)
                    {
                        self.error = Some(e.to_string());
                    }
                    if ui.button("Dismiss").clicked() {
                        self.recovered = None;
                    }
                });
            });
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.receive();
        if self.timer.is_some() {
            ctx.request_repaint_after(Duration::from_secs(10));
        }
        if self.ready && self.active.is_none() && self.dialog.is_none() {
            let dropped = kit::dropped(ctx);
            if !dropped.is_empty() {
                if self.timer.is_some() {
                    self.shell
                        .notice("Pause the schedule before adding folders");
                } else {
                    self.dialog = Some(Dialog::Track(dropped));
                }
            } else if self.timer.is_none()
                && ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::O))
            {
                self.pick();
            } else if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::S)) {
                self.capture();
            }
            for (page, key) in [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5]
                .into_iter()
                .enumerate()
            {
                if ctx.input_mut(|i| i.consume_key(Modifiers::ALT, key)) {
                    self.page = page;
                }
            }
        }
        self.shell.nav(
            ctx,
            &mut self.page,
            &[
                ("\u{e8b7}", "Folders"),
                ("\u{e81c}", "Timeline"),
                ("\u{e8a9}", "Compare"),
                ("\u{e721}", "Find versions"),
                ("\u{eda2}", "Storage"),
            ],
            "Ctrl+S   Snapshot\nCtrl+O   Add folders",
        );
        let t = self.shell.t;
        kit::body(t).show(ctx, |ui| {
            self.status(ui);
            if !self.ready {
                return;
            }
            ui.add_enabled_ui(self.active.is_none(), |ui| {
                ScrollArea::vertical()
                    .id_salt(("page", self.page))
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.page {
                        0 => self.sources(ui),
                        1 => self.timeline(ui),
                        2 => self.files(ui, false),
                        3 => self.files(ui, true),
                        _ => self.storage(ui),
                    });
            });
        });
        if self.active.is_none() {
            self.confirm(ctx);
        }
        if let Some(job) = self.job.take() {
            let name = job.name();
            if self.engine.as_ref().is_some_and(|e| e.submit(job)) {
                self.active = Some((name, None));
                self.error = None;
                ctx.request_repaint();
            } else {
                self.error = Some("Archive is busy. Retry shortly.".into());
            }
        }
        self.shell.finish(ctx);
    }
}

#[cfg(test)]
fn fixture() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("rewind-test-")
        .tempdir_in(std::env::current_dir().unwrap())
        .unwrap()
}
