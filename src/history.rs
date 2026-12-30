use crate::guard;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::{self, File, FileTimes},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::{Builder, NamedTempFile};

const CATALOG_LIMIT: usize = 8 * 1024 * 1024;
const MANIFEST_LIMIT: usize = 64 * 1024 * 1024;
const ENTRY_LIMIT: usize = 150_000;
const PREVIEW_LIMIT: usize = 16 * 1024;

#[derive(Default, Clone)]
pub struct Progress {
    pub file: String,
    pub done: usize,
    pub total: usize,
    pub bytes: u64,
}

#[derive(Default, Clone)]
pub struct Monitor {
    pub cancel: Arc<AtomicBool>,
    pub progress: Arc<Mutex<Progress>>,
}

impl Monitor {
    fn check(&self) -> Result<()> {
        ensure!(!self.cancel.load(Ordering::Relaxed), "Cancelled");
        Ok(())
    }

    fn at(&self, file: &str, done: usize, total: usize) -> Result<()> {
        self.check()?;
        let mut p = self.progress.lock().unwrap();
        p.file = file.into();
        p.done = done;
        p.total = total;
        Ok(())
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub path: String,
    pub bytes: u64,
    pub modified: Option<u64>,
    pub hash: Option<String>,
}

impl Entry {
    pub fn dir(&self) -> bool {
        self.hash.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub id: u64,
    pub folder: PathBuf,
    pub label: String,
    pub files: usize,
    pub logical: u64,
    pub added: u64,
    pub pinned: bool,
    manifest: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    version: u32,
    revision: u64,
    pub folders: Vec<PathBuf>,
    pub snapshots: Vec<Summary>,
}

impl Default for Catalog {
    fn default() -> Self {
        Self {
            version: 1,
            revision: 0,
            folders: vec![],
            snapshots: vec![],
        }
    }
}

impl Catalog {
    pub fn get(&self, id: u64) -> Result<&Summary> {
        self.snapshots
            .iter()
            .find(|s| s.id == id)
            .context("This snapshot is no longer available")
    }

    pub fn previous(&self, snap: &Summary) -> Option<u64> {
        self.snapshots
            .iter()
            .rev()
            .find(|s| s.folder == snap.folder && s.id < snap.id)
            .map(|s| s.id)
    }

    pub fn roots(&self) -> BTreeSet<&Path> {
        self.folders
            .iter()
            .chain(self.snapshots.iter().map(|s| &s.folder))
            .map(|p| p.as_path())
            .collect()
    }
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn limited(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    guard::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= limit,
        "Index or manifest exceeds the safe size limit"
    );
    Ok(bytes)
}

fn pending(parent: &Path, bytes: &[u8]) -> Result<NamedTempFile> {
    let mut f = NamedTempFile::new_in(parent)?;
    f.write_all(bytes)?;
    f.as_file().sync_all()?;
    Ok(f)
}

fn stream(mut input: &File, mut output: impl Write, monitor: &Monitor) -> Result<(String, u64)> {
    let mut hash = Sha256::new();
    let mut bytes = 0;
    let mut buf = vec![0; 256 * 1024];
    loop {
        monitor.check()?;
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        output.write_all(&buf[..n])?;
        bytes += n as u64;
        monitor.progress.lock().unwrap().bytes += n as u64;
    }
    Ok((format!("{:x}", hash.finalize()), bytes))
}

fn verify(file: &File, entry: &Entry, out: impl Write, monitor: &Monitor) -> Result<()> {
    ensure!(
        file.metadata()?.len() == entry.bytes,
        "Unexpected size for {}",
        entry.path
    );
    let (hash, _) = stream(file, out, monitor)?;
    ensure!(
        entry.hash.as_ref() == Some(&hash),
        "SHA-256 mismatch for {}. No recovery published",
        entry.path
    );
    Ok(())
}

fn validate(entries: &[Entry]) -> Result<(usize, u64)> {
    ensure!(
        entries.len() <= ENTRY_LIMIT,
        "Too many entries in one snapshot"
    );
    let mut names = HashSet::new();
    let mut folders = HashSet::new();
    let mut files = 0;
    let mut total = 0u64;
    for e in entries {
        guard::relative(&e.path)?;
        ensure!(
            names.insert(e.path.to_uppercase()),
            "Ambiguous Windows path: {}",
            e.path
        );
        if let Some((parent, _)) = e.path.rsplit_once('\\') {
            ensure!(
                folders.contains(parent),
                "Missing parent in snapshot: {}",
                e.path
            );
        }
        if let Some(hash) = &e.hash {
            ensure!(valid_hash(hash), "Invalid content identifier");
            files += 1;
            total = total
                .checked_add(e.bytes)
                .context("Invalid size in manifest")?;
        } else {
            ensure!(e.bytes == 0, "Invalid folder size");
            folders.insert(e.path.as_str());
        }
    }
    Ok((files, total))
}

pub struct Vault {
    root: PathBuf,
    manifests: PathBuf,
    objects: PathBuf,
    _guards: Vec<File>,
    pub catalog: Catalog,
}

impl Vault {
    pub fn load(app: &Path) -> Result<Self> {
        let mut guards = guard::tree(app)?;
        let app = guard::canonical(app)?;
        let root = app.join("history");
        let manifests = root.join("snapshots");
        let objects = root.join("objects");
        for path in [&root, &objects, &manifests] {
            guards.push(guard::make(path)?);
        }
        let index = root.join("catalog.json");
        let catalog: Catalog = if guard::info(&index)?.is_some() {
            serde_json::from_slice(&limited(&index, CATALOG_LIMIT)?)
                .context("Cannot read catalog; history was not modified")?
        } else {
            ensure!(
                fs::read_dir(&manifests)?.next().is_none()
                    && fs::read_dir(&objects)?.next().is_none(),
                "Catalog missing. Preserve the history directory and recover catalog.json from backup"
            );
            let empty = Catalog::default();
            pending(&root, &serde_json::to_vec(&empty)?)?.persist_noclobber(index)?;
            empty
        };
        ensure!(
            catalog.version == 1 && catalog.folders.len() <= 128,
            "Unsupported catalog"
        );
        let mut prior = 0;
        for s in &catalog.snapshots {
            ensure!(
                s.id > prior
                    && valid_hash(&s.manifest)
                    && s.files <= ENTRY_LIMIT
                    && s.label.len() <= 256,
                "Invalid history catalog"
            );
            prior = s.id;
        }
        for folder in catalog.roots() {
            ensure!(
                folder.is_absolute() && !guard::overlap(folder, &app),
                "Invalid source in catalog"
            );
        }
        Ok(Self {
            root,
            manifests,
            objects,
            _guards: guards,
            catalog,
        })
    }

    fn commit(&mut self, mut next: Catalog) -> Result<()> {
        next.revision = self
            .catalog
            .revision
            .checked_add(1)
            .context("Catalog revision overflow")?;
        let bytes = serde_json::to_vec(&next)?;
        ensure!(
            bytes.len() <= CATALOG_LIMIT,
            "Catalog full. Review retention first"
        );
        let path = self.root.join("catalog.json");
        ensure!(
            guard::info(&path)?.is_some(),
            "Catalog was moved. Reload history"
        );
        pending(&self.root, &bytes)?.persist(path)?;
        self.catalog = next;
        Ok(())
    }

    pub fn track(&mut self, folders: Vec<PathBuf>) -> Result<PathBuf> {
        let mut next = self.catalog.clone();
        let mut first = None;
        for path in folders {
            let _pins = guard::tree(&path)?;
            let folder = guard::canonical(&path)?;
            ensure!(
                !guard::overlap(&folder, self.root.parent().unwrap()),
                "Choose a folder separate from Rewind's data directory"
            );
            ensure!(
                !next.folders.iter().any(|f| guard::overlap(f, &folder)),
                "Already tracked or overlaps a tracked folder: {}",
                folder.display()
            );
            ensure!(
                next.folders.len() < 128,
                "Only 128 folders can be tracked at a time"
            );
            first.get_or_insert(folder.clone());
            next.folders.push(folder);
        }
        let first = first.context("Choose a folder to track")?;
        self.commit(next)?;
        Ok(first)
    }

    pub fn forget(&mut self, folder: &Path) -> Result<()> {
        let mut next = self.catalog.clone();
        next.folders.retain(|f| f != folder);
        self.commit(next)
    }

    pub fn pin(&mut self, id: u64) -> Result<()> {
        let mut next = self.catalog.clone();
        let snap = next
            .snapshots
            .iter_mut()
            .find(|s| s.id == id)
            .context("Snapshot not found")?;
        snap.pinned = !snap.pinned;
        self.commit(next)
    }

    fn manifest(&self, id: u64) -> Result<Vec<Entry>> {
        let s = self.catalog.get(id)?;
        let bytes = limited(&self.manifests.join(&s.manifest), MANIFEST_LIMIT)?;
        ensure!(
            digest(&bytes) == s.manifest,
            "Snapshot manifest failed validation. Keep the history folder intact"
        );
        let entries: Vec<Entry> = serde_json::from_slice(&bytes)?;
        ensure!(
            validate(&entries)? == (s.files, s.logical),
            "Manifest and catalog disagree"
        );
        Ok(entries)
    }

    fn blob(&self, e: &Entry) -> Result<File> {
        let hash = e.hash.as_ref().context("Select a file")?;
        ensure!(valid_hash(hash), "Invalid file identifier");
        let bucket = self.objects.join(&hash[..2]);
        let _pin = guard::pin(&bucket)?;
        guard::open(&bucket.join(hash))
            .with_context(|| format!("Missing or unavailable history for {}", e.path))
    }

    pub fn capture(&mut self, folder: &Path, label: String, m: &Monitor) -> Result<u64> {
        ensure!(
            self.catalog.folders.iter().any(|f| f == folder),
            "Track this folder first"
        );
        ensure!(
            label.len() <= 256 && !label.chars().any(char::is_control),
            "Use a shorter snapshot note"
        );
        let _pins = guard::tree(folder)?;
        let source = guard::canonical(folder)?;
        ensure!(
            !guard::overlap(&source, self.root.parent().unwrap()),
            "Cannot include Rewind's own data"
        );
        let id = now().max(
            self.catalog
                .snapshots
                .last()
                .map_or(1, |s| s.id.saturating_add(1)),
        );
        let mut scan = Capture {
            vault: self,
            source: &source,
            monitor: m,
            entries: vec![],
            verified: HashSet::new(),
            added: 0,
            path_bytes: 0,
        };
        scan.walk(&source)?;
        let (files, logical) = validate(&scan.entries)?;
        let data = serde_json::to_vec(&scan.entries)?;
        ensure!(
            data.len() <= MANIFEST_LIMIT,
            "This snapshot is too large. Choose smaller source folders"
        );
        let manifest = digest(&data);
        let dest = self.manifests.join(&manifest);
        if guard::info(&dest)?.is_none() {
            pending(&self.root, &data)?.persist_noclobber(&dest)?;
        }
        ensure!(
            digest(&limited(&dest, MANIFEST_LIMIT)?) == manifest,
            "Cannot verify the manifest"
        );
        let mut next = self.catalog.clone();
        next.snapshots.push(Summary {
            id,
            folder: folder.to_owned(),
            label,
            files,
            logical,
            added: scan.added,
            pinned: false,
            manifest,
        });
        m.check()?;
        self.commit(next)?;
        Ok(id)
    }

    pub fn verify_all(&self, id: u64, m: &Monitor) -> Result<usize> {
        let entries = self.manifest(id)?;
        for (i, entry) in entries.iter().enumerate() {
            m.at(&entry.path, i, entries.len())?;
            if !entry.dir() {
                verify(&self.blob(entry)?, entry, std::io::sink(), m)?;
            }
        }
        Ok(self.catalog.get(id)?.files)
    }
}

struct Capture<'a> {
    vault: &'a Vault,
    source: &'a Path,
    monitor: &'a Monitor,
    entries: Vec<Entry>,
    verified: HashSet<String>,
    added: u64,
    path_bytes: usize,
}

impl Capture<'_> {
    fn walk(&mut self, dir: &Path) -> Result<()> {
        let _pin = guard::pin(dir)?;
        let mut names = vec![];
        for child in fs::read_dir(dir).with_context(|| dir.display().to_string())? {
            self.monitor.check()?;
            let path = child?.path();
            let rel = path
                .strip_prefix(self.source)?
                .to_str()
                .context("Only Unicode names are supported")?;
            guard::relative(rel)?;
            self.path_bytes += rel.len() + 140;
            ensure!(
                self.path_bytes <= MANIFEST_LIMIT && self.entries.len() + names.len() < ENTRY_LIMIT,
                "Source too large; track smaller folders instead"
            );
            names.push(path);
        }
        names.sort();
        for path in names {
            ensure!(
                self.entries.len() < ENTRY_LIMIT,
                "Entry limit reached; choose a smaller folder"
            );
            let name = path.strip_prefix(self.source)?.to_str().unwrap().to_owned();
            self.monitor.at(&name, self.entries.len(), 0)?;
            let meta =
                guard::info(&path)?.with_context(|| format!("File moved: {name}. Try again"))?;
            if meta.is_dir() {
                self.entries.push(Entry {
                    path: name,
                    bytes: 0,
                    hash: None,
                    modified: None,
                });
                self.walk(&path)?;
                continue;
            }
            // The read handle denies writers and renames while we copy and validate.
            let mut input = guard::open(&path)?;
            let before = input.metadata()?;
            let (hash, bytes) = stream(&input, std::io::sink(), self.monitor)?;
            let after = input.metadata()?;
            ensure!(
                bytes == before.len()
                    && bytes == after.len()
                    && before.modified()? == after.modified()?,
                "File changed: {name}. Retry"
            );
            let modified = before
                .modified()?
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|d| d.as_millis() as u64);
            let entry = Entry {
                path: name,
                bytes,
                modified,
                hash: Some(hash.clone()),
            };
            if self.verified.insert(hash.clone()) {
                let bucket = self.vault.objects.join(&hash[..2]);
                let _guard = guard::make(&bucket)?;
                let object = bucket.join(&hash);
                if guard::info(&object)?.is_none() {
                    input.rewind()?;
                    let mut staged = NamedTempFile::new_in(&self.vault.root)?;
                    verify(&input, &entry, &mut staged, self.monitor)?;
                    staged.as_file().sync_all()?;
                    drop(staged.persist_noclobber(&object)?);
                    self.added += bytes;
                }
                verify(
                    &guard::open(&object)?,
                    &entry,
                    std::io::sink(),
                    self.monitor,
                )?;
            }
            self.entries.push(entry);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Added,
    Changed,
    Removed,
    Same,
    Prior,
    Current,
}

impl Change {
    pub fn text(self) -> &'static str {
        match self {
            Self::Added => "Added",
            Self::Changed => "Changed",
            Self::Removed => "Removed",
            Self::Same => "Unchanged",
            Self::Prior => "Earlier",
            Self::Current => "Latest",
        }
    }
}

#[derive(Clone)]
pub struct Row {
    pub id: u64,
    pub entry: Entry,
    pub status: Change,
}

#[derive(Default)]
pub struct Listing {
    pub rows: Vec<Row>,
    pub truncated: bool,
}

pub struct Preview {
    pub text: String,
    pub diff: Option<String>,
    pub truncated: bool,
    pub image: Option<Arc<pulse_ui::egui::ColorImage>>,
    textual: bool,
}

fn thumbnail(file: &File) -> Option<Arc<pulse_ui::egui::ColorImage>> {
    let mut reader = image::ImageReader::new(std::io::BufReader::new(file))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?.thumbnail(400, 250).to_rgba8();
    Some(Arc::new(
        pulse_ui::egui::ColorImage::from_rgba_unmultiplied(
            [image.width() as usize, image.height() as usize],
            image.as_raw(),
        ),
    ))
}

impl Vault {
    pub fn compare(&self, id: u64, base: Option<u64>, m: &Monitor) -> Result<Listing> {
        let mut before = BTreeMap::new();
        if let Some(b) = base {
            ensure!(
                self.catalog.get(id)?.folder == self.catalog.get(b)?.folder,
                "Choose snapshots from one folder"
            );
            for e in self.manifest(b)? {
                before.insert(e.path.clone(), e);
            }
        }
        m.check()?;
        let mut rows = vec![];
        for entry in self.manifest(id)? {
            let status = match before.remove(&entry.path) {
                None => Change::Added,
                Some(e) if e.hash == entry.hash => Change::Same,
                _ => Change::Changed,
            };
            rows.push(Row { id, entry, status });
        }
        if let Some(id) = base {
            rows.extend(before.into_values().map(|entry| Row {
                id,
                entry,
                status: Change::Removed,
            }));
        }
        rows.sort_by(|a, b| a.entry.path.cmp(&b.entry.path));
        Ok(Listing {
            rows,
            truncated: false,
        })
    }

    pub fn search(&self, root: &Path, query: &str, m: &Monitor) -> Result<Listing> {
        let query = query.trim().to_lowercase();
        let all: Vec<_> = self
            .catalog
            .snapshots
            .iter()
            .rev()
            .filter(|s| s.folder == root)
            .collect();
        let mut current = HashSet::new();
        let mut seen = HashSet::new();
        let mut list = Listing::default();
        let mut weight = 0;
        for (i, s) in all.iter().enumerate() {
            m.at(&s.label, i, all.len())?;
            for entry in self.manifest(s.id)? {
                if entry.dir() || !entry.path.to_lowercase().contains(&query) {
                    continue;
                }
                if i == 0 {
                    current.insert(entry.path.clone());
                }
                if !seen.insert((entry.path.clone(), entry.hash.clone())) {
                    continue;
                }
                let status = if i == 0 {
                    Change::Current
                } else if current.contains(&entry.path) {
                    Change::Prior
                } else {
                    Change::Removed
                };
                weight += entry.path.len();
                list.rows.push(Row {
                    id: s.id,
                    entry,
                    status,
                });
                if list.rows.len() >= 50_000 || weight > 16 * 1024 * 1024 {
                    list.truncated = true;
                    return Ok(list);
                }
            }
        }
        Ok(list)
    }

    fn verified_preview(&self, entry: &Entry, m: &Monitor) -> Result<Preview> {
        let mut file = self.blob(entry)?;
        verify(&file, entry, std::io::sink(), m)?;
        file.rewind()?;
        if entry.bytes <= 8 * 1024 * 1024
            && let Some(image) = thumbnail(&file)
        {
            return Ok(Preview {
                text: String::new(),
                image: Some(image),
                diff: None,
                truncated: false,
                textual: false,
            });
        }
        file.rewind()?;
        let mut buf = Vec::new();
        file.take(PREVIEW_LIMIT as u64).read_to_end(&mut buf)?;
        let truncated = entry.bytes > PREVIEW_LIMIT as u64;
        if !buf.contains(&0) {
            let slice = match std::str::from_utf8(&buf) {
                Ok(text) => Some(text),
                Err(e) if truncated && e.error_len().is_none() => {
                    std::str::from_utf8(&buf[..e.valid_up_to()]).ok()
                }
                _ => None,
            };
            if let Some(text) = slice {
                return Ok(Preview {
                    text: text.to_owned(),
                    image: None,
                    diff: None,
                    truncated,
                    textual: true,
                });
            }
        }
        let mut out = String::from("Binary   ·   first 256 bytes\n");
        for (i, line) in buf
            .iter()
            .take(256)
            .copied()
            .collect::<Vec<_>>()
            .chunks(16)
            .enumerate()
        {
            out.push_str(&format!("\n{:04x}    {:02x?}", i * 16, line));
        }
        Ok(Preview {
            text: out,
            image: None,
            diff: None,
            truncated: entry.bytes > 256,
            textual: false,
        })
    }

    pub fn preview(&self, row: &Row, base: Option<u64>, m: &Monitor) -> Result<Preview> {
        let mut preview = self.verified_preview(&row.entry, m)?;
        if row.status == Change::Changed
            && preview.textual
            && let Some(id) = base
            && let Some(old) = self
                .manifest(id)?
                .into_iter()
                .find(|e| e.path == row.entry.path && !e.dir())
        {
            let previous = self.verified_preview(&old, m)?;
            if previous.textual {
                preview.truncated |= previous.truncated;
                let changes = similar::TextDiff::configure()
                    .timeout(Duration::from_millis(300))
                    .diff_lines(&previous.text, &preview.text)
                    .unified_diff()
                    .header("Comparison", "Snapshot")
                    .to_string();
                preview.diff = Some(if changes.is_empty() {
                    "No differences inside this preview.".into()
                } else {
                    changes
                });
            }
        }
        Ok(preview)
    }

    pub fn recover(
        &self,
        parent: &Path,
        id: u64,
        selected: &BTreeSet<String>,
        m: &Monitor,
    ) -> Result<PathBuf> {
        ensure!(!selected.is_empty(), "Select files or folders first");
        let _pins = guard::tree(parent)?;
        let parent = guard::canonical(parent)?;
        ensure!(
            !guard::within(&parent, self.root.parent().unwrap())
                && !self
                    .catalog
                    .roots()
                    .iter()
                    .any(|p| guard::within(&parent, p)),
            "Choose a different folder, separate from sources and Rewind's data"
        );
        let entries = self.manifest(id)?;
        let names: HashSet<_> = entries.iter().map(|e| e.path.as_str()).collect();
        ensure!(
            selected.iter().all(|s| names.contains(s.as_str())),
            "Selection is no longer available"
        );
        let keep = |e: &Entry| {
            Path::new(&e.path)
                .ancestors()
                .filter_map(Path::to_str)
                .any(|p| selected.contains(p))
        };
        let to_copy: Vec<_> = entries.iter().filter(|e| keep(e)).collect();
        let staged = Builder::new()
            .prefix("Rewind recovered - ")
            .tempdir_in(parent)?;
        {
            let _stage = guard::pin(staged.path())?;
            for (i, e) in to_copy.iter().enumerate() {
                m.at(&e.path, i, to_copy.len())?;
                let mut parents = vec![];
                let mut dest = staged.path().to_owned();
                let mut parts = e.path.split('\\').peekable();
                while let Some(name) = parts.next() {
                    dest.push(name);
                    if parts.peek().is_some() || e.dir() {
                        parents.push(guard::make(&dest)?);
                    }
                }
                if e.dir() {
                    continue;
                }
                let mut f = File::create_new(&dest)?;
                verify(&self.blob(e)?, e, &mut f, m)?;
                f.sync_all()?;
                if let Some(ms) = e.modified {
                    let modified = UNIX_EPOCH
                        .checked_add(Duration::from_millis(ms))
                        .context("Invalid timestamp")?;
                    f.set_times(FileTimes::new().set_modified(modified))?;
                }
                drop(f);
                verify(&guard::open(&dest)?, e, std::io::sink(), m)?;
            }
        }
        m.check()?;
        Ok(staged.keep())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    revision: u64,
    pub keep: usize,
    pub days: u32,
    pub expired: Vec<u64>,
    pub logical: u64,
    pub disk: u64,
    pub reclaim: u64,
    unused: BTreeMap<PathBuf, u64>,
}

impl Vault {
    pub fn plan(&self, keep: usize, days: u32, m: &Monitor) -> Result<Plan> {
        ensure!(keep > 0, "Always keep the newest snapshot");
        let mut counts = HashMap::new();
        let mut live = HashSet::new();
        let mut seen = HashSet::new();
        let mut plan = Plan {
            revision: self.catalog.revision,
            keep,
            days,
            expired: vec![],
            logical: 0,
            disk: 0,
            reclaim: 0,
            unused: BTreeMap::new(),
        };
        let cutoff = now().saturating_sub(u64::from(days) * 86_400_000);
        for (i, s) in self.catalog.snapshots.iter().rev().enumerate() {
            m.at(&s.label, i, self.catalog.snapshots.len())?;
            let n = counts.entry(&s.folder).or_insert(0);
            *n += 1;
            plan.logical = plan.logical.saturating_add(s.logical);
            if !s.pinned && *n > keep && (days == 0 || s.id < cutoff) {
                plan.expired.push(s.id);
            } else if seen.insert(&s.manifest) {
                live.insert(self.manifests.join(&s.manifest));
                for e in self.manifest(s.id)? {
                    if let Some(hash) = e.hash {
                        live.insert(self.objects.join(&hash[..2]).join(hash));
                        ensure!(
                            live.len() <= 1_000_000,
                            "Too many objects to plan cleanup safely"
                        );
                    }
                }
            }
        }
        let mut inspect = |dir: &Path, prefix: &str| -> Result<()> {
            for item in fs::read_dir(dir)? {
                m.check()?;
                let file = item?;
                let name = file.file_name().to_string_lossy().into_owned();
                if !valid_hash(&name) || !name.starts_with(prefix) {
                    continue;
                }
                let path = file.path();
                let meta = guard::info(&path)?.context("History changed during inspection")?;
                ensure!(meta.is_file(), "Unexpected object in the history store");
                plan.disk = plan.disk.saturating_add(meta.len());
                if !live.remove(&path) {
                    plan.reclaim = plan.reclaim.saturating_add(meta.len());
                    plan.unused.insert(path, meta.len());
                    ensure!(
                        plan.unused.len() <= 1_000_000,
                        "Too many objects for one cleanup"
                    );
                }
            }
            Ok(())
        };
        inspect(&self.manifests, "")?;
        for bucket in fs::read_dir(&self.objects)? {
            let bucket = bucket?;
            let prefix = bucket.file_name().to_string_lossy().into_owned();
            if prefix.len() == 2
                && prefix
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                let _pin = guard::pin(&bucket.path())?;
                inspect(&bucket.path(), &prefix)?;
            }
        }
        ensure!(
            live.is_empty(),
            "Kept history is incomplete. Cleanup stopped; verify your snapshots"
        );
        Ok(plan)
    }

    pub fn prune(&mut self, plan: &Plan, m: &Monitor) -> Result<usize> {
        ensure!(
            plan == &self.plan(plan.keep, plan.days, m)?,
            "History changed. Review a fresh estimate before applying retention"
        );
        let ids: HashSet<_> = plan.expired.iter().collect();
        let mut next = self.catalog.clone();
        next.snapshots.retain(|s| !ids.contains(&s.id));
        m.check()?;
        // Publish the reduced reference set first. A crash leaves only reclaimable objects.
        self.commit(next)?;
        for (i, path) in plan.unused.keys().enumerate() {
            let remove = || -> Result<()> {
                m.at("Reclaiming unused data", i, plan.unused.len())?;
                let _pin = guard::pin(path.parent().unwrap())?;
                ensure!(
                    guard::info(path)?.is_some_and(|m| m.is_file()),
                    "History changed during cleanup"
                );
                fs::remove_file(path)?;
                Ok(())
            };
            remove().context(
                "Retention was applied, but some unused data remains. Review storage again",
            )?;
        }
        Ok(ids.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Vault, PathBuf, PathBuf) {
        let tmp = crate::fixture();
        let app = tmp.path().join("app");
        let source = tmp.path().join("tracked");
        let parent = tmp.path().join("output");
        for p in [&app, &source, &parent] {
            fs::create_dir(p).unwrap();
        }
        let mut vault = Vault::load(&app).unwrap();
        let source = vault.track(vec![source]).unwrap();
        (tmp, vault, source, parent)
    }

    #[test]
    fn timeline_handles_deduplication_renames_versions_and_removed_children() {
        let (tmp, mut v, src, parent) = setup();
        let m = Monitor::default();
        fs::create_dir(src.join("notes")).unwrap();
        fs::write(src.join("notes\\report.txt"), b"alpha\n").unwrap();
        fs::write(src.join("copy"), b"alpha\n").unwrap();
        let a = v.capture(&src, "First".into(), &m).unwrap();
        assert_eq!(v.catalog.get(a).unwrap().added, 6);
        fs::rename(src.join("copy"), src.join("renamed")).unwrap();
        fs::write(src.join("notes\\report.txt"), b"beta\n").unwrap();
        let b = v.capture(&src, "Second".into(), &m).unwrap();
        assert_eq!(v.catalog.get(b).unwrap().added, 5);
        drop(v);
        let v = Vault::load(&tmp.path().join("app")).unwrap();
        let listing = v.compare(b, Some(a), &m).unwrap();
        let changed = listing
            .rows
            .iter()
            .find(|e| e.status == Change::Changed)
            .unwrap();
        let preview = v.preview(changed, Some(a), &m).unwrap();
        let diff = preview.diff.unwrap();
        assert!(diff.contains("-alpha") && diff.contains("+beta"));
        let removed = listing
            .rows
            .iter()
            .find(|e| e.status == Change::Removed)
            .unwrap();
        assert_eq!(removed.id, a);
        let found = v.search(&src, "REPORT", &m).unwrap();
        assert_eq!(found.rows.len(), 2);
        assert!(v.search(&src, "copy", &m).unwrap().rows[0].status == Change::Removed);
        let recovered = v
            .recover(&parent, a, &BTreeSet::from(["notes".into()]), &m)
            .unwrap();
        assert_eq!(
            fs::read(recovered.join("notes\\report.txt")).unwrap(),
            b"alpha\n"
        );
        assert!(!recovered.join("copy").exists());
        assert_eq!(fs::read(src.join("notes\\report.txt")).unwrap(), b"beta\n");
        assert_eq!(v.verify_all(b, &m).unwrap(), 2);
    }

    #[test]
    fn stored_images_and_multibyte_text_preview_without_originals() {
        let (_tmp, mut v, src, _) = setup();
        let m = Monitor::default();
        let photo = src.join("tile.png");
        image::save_buffer(&photo, &[22, 64, 90, 255], 1, 1, image::ColorType::Rgba8).unwrap();
        let text = "a".repeat(PREVIEW_LIMIT - 1) + "é";
        fs::write(src.join("note"), text).unwrap();
        let id = v.capture(&src, "Preview".into(), &m).unwrap();
        fs::remove_file(photo).unwrap();
        let list = v.compare(id, None, &m).unwrap();
        for row in &list.rows {
            let preview = v.preview(row, None, &m).unwrap();
            if row.entry.path == "note" {
                assert!(preview.truncated && preview.textual);
                assert_eq!(preview.text.len(), PREVIEW_LIMIT - 1);
            } else {
                assert!(preview.image.is_some());
            }
        }
    }

    #[test]
    fn corrupt_blob_or_manifest_never_publishes_recovery_or_touches_source() {
        let (_tmp, mut v, src, parent) = setup();
        let m = Monitor::default();
        fs::write(src.join("part"), b"important").unwrap();
        let snap = v.capture(&src, "".into(), &m).unwrap();
        let hash = digest(b"important");
        fs::write(v.objects.join(&hash[..2]).join(hash), b"corrupted").unwrap();
        assert!(v.verify_all(snap, &m).is_err());
        assert!(
            v.recover(&parent, snap, &BTreeSet::from(["part".into()]), &m)
                .is_err()
        );
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
        assert!(v.capture(&src, "".into(), &m).is_err());
        assert_eq!(v.catalog.snapshots.len(), 1);
        fs::write(
            v.manifests.join(&v.catalog.get(snap).unwrap().manifest),
            "[]",
        )
        .unwrap();
        assert!(v.plan(1, 0, &m).is_err());
        assert_eq!(fs::read(src.join("part")).unwrap(), b"important");
    }

    #[test]
    fn retention_rechecks_plan_and_preserves_shared_and_pinned_content() {
        let (_tmp, mut v, src, _parent) = setup();
        let m = Monitor::default();
        fs::write(src.join("same"), b"unchanged").unwrap();
        let a = v.capture(&src, "".into(), &m).unwrap();
        fs::write(src.join("extra"), b"only here").unwrap();
        let b = v.capture(&src, "".into(), &m).unwrap();
        fs::remove_file(src.join("extra")).unwrap();
        let c = v.capture(&src, "".into(), &m).unwrap();
        let stale = v.plan(1, 0, &m).unwrap();
        v.pin(a).unwrap();
        assert!(v.prune(&stale, &m).is_err());
        let plan = v.plan(1, 0, &m).unwrap();
        assert_eq!(plan.expired, vec![b]);
        assert!(plan.reclaim >= 9);
        v.prune(&plan, &m).unwrap();
        assert_eq!(v.verify_all(a, &m).unwrap(), 1);
        assert_eq!(v.verify_all(c, &m).unwrap(), 1);
        assert_eq!(v.plan(1, 0, &m).unwrap().reclaim, 0);
    }

    #[test]
    fn rejects_overlap_invalid_windows_paths_and_cancelled_capture() {
        let (tmp, mut v, src, _parent) = setup();
        let m = Monitor::default();
        for name in [
            "..\\escape",
            "ok\\..\\file",
            "NUL.txt",
            "a:b",
            "C:\\a",
            "\\\\bad\\name",
            "a/b",
            "foo.",
            "LPT²",
            "a\\",
            "hi\\con",
        ] {
            assert!(guard::relative(name).is_err(), "{name}");
        }
        assert!(v.track(vec![tmp.path().to_owned()]).is_err());
        fs::write(src.join("a"), b"1").unwrap();
        let id = v.capture(&src, "".into(), &m).unwrap();
        assert!(
            v.recover(&src, id, &BTreeSet::from(["a".into()]), &m)
                .is_err()
        );
        m.cancel.store(true, Ordering::Relaxed);
        assert!(v.capture(&src, "".into(), &m).is_err());
        assert_eq!(v.catalog.snapshots.len(), 1);
    }
}
