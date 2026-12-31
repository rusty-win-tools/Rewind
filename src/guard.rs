use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::ErrorKind,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf, Prefix},
};
use windows_sys::Win32::Storage::FileSystem::*;

pub fn component(name: &str) -> Result<()> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_uppercase();
    let device = ["COM", "LPT"].iter().any(|p| {
        stem.strip_prefix(p)
            .is_some_and(|s| s.chars().count() == 1 && "0123456789¹²³".contains(s))
    });
    ensure!(
        !name.is_empty()
            && !name.ends_with(['.', ' '])
            && !name.contains([':', '/', '\\', '"', '?', '*', '<', '>', '|'])
            && !name.chars().any(char::is_control)
            && !matches!(
                stem.as_str(),
                "NUL" | "PRN" | "AUX" | "CON" | "CONIN$" | "CONOUT$"
            )
            && !device,
        "Unsafe or reserved name: {name:?}"
    );
    Ok(())
}

pub fn relative(name: &str) -> Result<()> {
    ensure!(
        name.len() <= 8192 && name.split('\\').count() <= 96,
        "Path too deep or long"
    );
    name.split('\\').try_for_each(component)
}

pub fn local(path: &Path) -> Result<()> {
    let text = path.to_str().context("Only Unicode paths are supported")?;
    let mut parts = path.components();
    let Some(Component::Prefix(p)) = parts.next() else {
        bail!("Choose an absolute path on a local disk")
    };
    let Prefix::Disk(letter) = p.kind() else {
        bail!("Choose a local disk, not a network or device path")
    };
    ensure!(
        parts.next() == Some(Component::RootDir) && text.as_bytes().get(2) == Some(&b'\\'),
        "Choose a local folder"
    );
    if text.len() > 3 {
        relative(&text[3..])?;
    }
    let drive = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // Only local removable disks, fixed disks and RAM disks.
    ensure!(
        matches!(unsafe { GetDriveTypeW(drive.as_ptr()) }, 2 | 3 | 6),
        "The drive is not local or is unavailable"
    );
    Ok(())
}

fn ordinary(meta: &Metadata) -> Result<()> {
    ensure!(
        meta.file_attributes()
            & (FILE_ATTRIBUTE_REPARSE_POINT
                | FILE_ATTRIBUTE_OFFLINE
                | FILE_ATTRIBUTE_RECALL_ON_OPEN
                | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
            == 0,
        "Links, junctions and cloud placeholders are not followed. Make the folder fully local first"
    );
    Ok(())
}

pub fn info(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ordinary(&meta).with_context(|| path.display().to_string())?;
            Ok(Some(meta))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
    }
}

pub fn pin(path: &Path) -> Result<File> {
    ensure!(
        info(path)?.is_some_and(|m| m.is_dir()),
        "Folder unavailable: {}",
        path.display()
    );
    let dir = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_NO_RECALL,
        )
        .open(path)
        .with_context(|| format!("Cannot guard {}", path.display()))?;
    let meta = dir.metadata()?;
    ordinary(&meta)?;
    ensure!(meta.is_dir(), "Not a folder: {}", path.display());
    Ok(dir)
}

// Keep each ancestor open without delete sharing through the operation.
pub fn tree(path: &Path) -> Result<Vec<File>> {
    local(path)?;
    let mut dirs: Vec<_> = path.ancestors().collect();
    dirs.reverse();
    dirs.into_iter().map(pin).collect()
}

pub fn make(dir: &Path) -> Result<File> {
    if info(dir)?.is_none() {
        fs::create_dir(dir)?;
    }
    pin(dir)
}

pub fn open(path: &Path) -> Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL)
        .open(path)
        .with_context(|| format!("Cannot read {}", path.display()))?;
    let meta = f.metadata()?;
    ordinary(&meta).with_context(|| format!("Cannot use {}", path.display()))?;
    ensure!(meta.is_file(), "Not a regular file: {}", path.display());
    Ok(f)
}

pub fn overlap(a: &Path, b: &Path) -> bool {
    within(a, b) || within(b, a)
}

pub fn within(path: &Path, dir: &Path) -> bool {
    Path::new(&path.to_string_lossy().to_uppercase())
        .starts_with(dir.to_string_lossy().to_uppercase())
}

pub fn canonical(path: &Path) -> Result<PathBuf> {
    let expanded = fs::canonicalize(path)?;
    let text = expanded.to_str().context("Not a Unicode path")?;
    let path = PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text));
    local(&path)?;
    Ok(path)
}
