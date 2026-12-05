//! Copies the camera roll (the phone's DCIM folder) over AFC, the media file service the
//! phone exposes to trusted computers. Files are copied unchanged, in original quality, and
//! each one is checked with SHA-256 after it is written.

use crate::{device::Device, Cancel};
use anyhow::{Context, Result};
use idevice::{
    afc::{opcode::AfcFopenMode, AfcClient},
    IdeviceService,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::Write as _,
    path::{Path, PathBuf},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ROOT: &str = "/DCIM";
/// Name of the checksum list written into the destination folder.
pub const MANIFEST: &str = "manifest.tsv";

/// Which files to export.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kinds {
    /// Everything in the camera roll.
    #[default]
    All,
    /// Photos only (plus their `.AAE` edit files).
    Photos,
    /// Videos only.
    Videos,
}

impl Kinds {
    pub const ALL: [Kinds; 3] = [Kinds::All, Kinds::Photos, Kinds::Videos];

    pub fn title(self) -> &'static str {
        match self {
            Kinds::All => "Photos and videos",
            Kinds::Photos => "Photos only",
            Kinds::Videos => "Videos only",
        }
    }

    /// Why someone would pick this option.
    pub fn benefit(self) -> &'static str {
        match self {
            Kinds::All => {
                "Complete copy of your camera roll, including Live Photo clips. Nothing is left behind."
            }
            Kinds::Photos => {
                "Much smaller and faster than a full copy, because videos usually take most of the space."
            }
            Kinds::Videos => {
                "Frees up the most space on the iPhone once copied, since videos are the largest files."
            }
        }
    }

    fn wants(self, path: &str) -> bool {
        let ext = path
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        const PHOTO: &[&str] = &[
            "heic", "heif", "jpg", "jpeg", "png", "gif", "dng", "tif", "tiff", "webp", "aae",
        ];
        const VIDEO: &[&str] = &["mov", "mp4", "m4v", "hevc", "avi", "3gp"];
        match self {
            Kinds::All => true,
            Kinds::Photos => PHOTO.contains(&ext.as_str()),
            Kinds::Videos => VIDEO.contains(&ext.as_str()),
        }
    }
}

/// How files are arranged in the destination folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layout {
    /// `2026/2026-03/IMG_0001.HEIC`, by the date the file was created on the phone.
    #[default]
    ByMonth,
    /// `DCIM/100APPLE/IMG_0001.HEIC`, exactly as stored on the iPhone.
    AsOnIphone,
}

impl Layout {
    pub const ALL: [Layout; 2] = [Layout::ByMonth, Layout::AsOnIphone];

    pub fn title(self) -> &'static str {
        match self {
            Layout::ByMonth => "Sort into year and month folders",
            Layout::AsOnIphone => "Keep the iPhone's folders",
        }
    }

    pub fn benefit(self) -> &'static str {
        match self {
            Layout::ByMonth => "Easy to browse and find photos by date, e.g. 2026/2026-03.",
            Layout::AsOnIphone => {
                "An exact mirror of the phone (DCIM/100APPLE), handy for other photo tools."
            }
        }
    }
}

/// Choices for an export run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub kinds: Kinds,
    pub layout: Layout,
}

/// Events reported while exporting.
#[derive(Clone, Debug)]
pub enum Event {
    /// Listing finished: how many files and bytes are on the phone.
    Found { files: usize, bytes: u64 },
    /// Starting to copy file `index` (1-based) of `total`.
    Copying {
        index: usize,
        total: usize,
        path: String,
    },
    /// A file could not be copied; the run continues with the next one.
    Failed { path: String, error: String },
}

/// Outcome of an export run.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub copied: usize,
    pub already_had: usize,
    pub failed: Vec<String>,
    pub cancelled: bool,
    pub manifest: PathBuf,
}

struct Entry {
    remote: String,
    size: u64,
    /// Seconds since 1970, as reported by the phone.
    modified: i64,
    /// `(year, month)` the file was created on the phone.
    created: (i32, u32),
}

async fn list_all(afc: &mut AfcClient, on_event: &mut (dyn FnMut(Event) + Send)) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    let mut stack = vec![ROOT.to_string()];
    while let Some(dir) = stack.pop() {
        let names = afc
            .list_dir(&dir)
            .await
            .with_context(|| format!("Cannot list {dir}"))?;
        for n in names {
            if n == "." || n == ".." || n.is_empty() {
                continue;
            }
            let path = format!("{dir}/{n}");
            let info = match afc.get_file_info(&path).await {
                Ok(i) => i,
                Err(e) => {
                    on_event(Event::Failed {
                        path,
                        error: e.to_string(),
                    });
                    continue;
                }
            };
            match info.st_ifmt.as_str() {
                "S_IFDIR" => stack.push(path),
                "S_IFREG" => out.push(Entry {
                    remote: path,
                    size: info.size as u64,
                    modified: info.modified.and_utc().timestamp(),
                    created: {
                        use chrono::Datelike;
                        // Fall back to the modified time if the phone reports no creation time.
                        let t = if info.creation.and_utc().timestamp() > 0 {
                            info.creation
                        } else {
                            info.modified
                        };
                        (t.year(), t.month())
                    },
                }),
                _ => {}
            }
        }
    }
    out.sort_by(|a, b| a.remote.cmp(&b.remote));
    Ok(out)
}

/// Loads the manifest from an earlier run: phone path -> (size, local path relative to dest).
///
/// The manifest is tab-separated because file names on the iPhone never contain tabs.
fn load_manifest(path: &Path) -> HashMap<String, (u64, String)> {
    let mut m = HashMap::new();
    if let Ok(text) = std::fs::read_to_string(path) {
        for line in text.lines().skip(1) {
            let cols: Vec<&str> = line.split('\t').collect();
            if let [phone, local, size, _sha, _mtime] = cols[..] {
                if let Ok(size) = size.parse() {
                    m.insert(phone.to_string(), (size, local.to_string()));
                }
            }
        }
    }
    m
}

/// Where a phone file goes, relative to the destination, as `/`-separated parts.
fn relative_path(e: &Entry, layout: Layout) -> String {
    let name = e.remote.rsplit('/').next().unwrap_or(&e.remote);
    match layout {
        Layout::AsOnIphone => e.remote.trim_start_matches('/').to_string(),
        Layout::ByMonth => {
            let (y, m) = e.created;
            format!("{y}/{y}-{m:02}/{name}")
        }
    }
}

fn join(dest: &Path, rel: &str) -> PathBuf {
    let mut p = dest.to_path_buf();
    for part in rel.split('/') {
        p.push(part);
    }
    p
}

/// Adds ` (2)`, ` (3)`... before the extension until the name is unused, so two different
/// phone files with the same name never overwrite each other.
fn unique(dest: &Path, rel: &str, taken: &std::collections::HashSet<String>) -> String {
    if !taken.contains(rel) && !join(dest, rel).exists() {
        return rel.to_string();
    }
    let (stem, ext) = match rel.rsplit_once('.') {
        Some((s, e)) if !s.ends_with('/') => (s.to_string(), format!(".{e}")),
        _ => (rel.to_string(), String::new()),
    };
    (2..)
        .map(|n| format!("{stem} ({n}){ext}"))
        .find(|c| !taken.contains(c) && !join(dest, c).exists())
        .unwrap()
}

async fn sha256_file(path: &Path) -> Result<String> {
    let mut f = tokio::fs::File::open(path).await?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Copies one file to `<target>.part`, hashing while it streams, then checks size and hash
/// on disk before renaming it into place.
async fn copy_one(afc: &mut AfcClient, e: &Entry, target: &Path) -> Result<String> {
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut part = target.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);

    let mut fd = afc.open(&e.remote, AfcFopenMode::RdOnly).await?;
    let mut out = tokio::fs::File::create(&part).await?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = fd.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        out.write_all(&buf[..n]).await?;
        total += n as u64;
    }
    out.flush().await?;
    out.sync_all().await?;
    drop(out);
    fd.close().await?;

    let hash = hex::encode(h.finalize());
    anyhow::ensure!(
        total == e.size,
        "size mismatch: phone says {} bytes, got {total}",
        e.size
    );
    let on_disk = sha256_file(&part).await?;
    anyhow::ensure!(on_disk == hash, "file on disk does not match what was received");
    tokio::fs::rename(&part, target).await?;
    // Keep the phone's timestamp so photo viewers sort files by when they were taken.
    if let Ok(f) = std::fs::File::options().write(true).open(target) {
        let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(e.modified.max(0) as u64);
        let _ = f.set_modified(when);
    }
    Ok(hash)
}

/// Copies the camera roll into `dest`, following `opts`.
///
/// Files already listed in `dest/manifest.tsv` with the same size are skipped, so running it
/// again only copies new or previously failed files.
pub async fn run(
    dev: &Device,
    dest: &Path,
    opts: Options,
    cancel: &Cancel,
    on_event: &mut (dyn FnMut(Event) + Send),
) -> Result<Report> {
    std::fs::create_dir_all(dest).with_context(|| format!("Cannot create {}", dest.display()))?;
    let mut afc = AfcClient::connect(&*dev.provider)
        .await
        .context("Opening the photo file service failed")?;

    let mut entries = list_all(&mut afc, on_event).await?;
    entries.retain(|e| opts.kinds.wants(&e.remote));
    on_event(Event::Found {
        files: entries.len(),
        bytes: entries.iter().map(|e| e.size).sum(),
    });

    let manifest_path = dest.join(MANIFEST);
    let previous = load_manifest(&manifest_path);
    let mut taken: std::collections::HashSet<String> = previous.values().map(|(_, l)| l.clone()).collect();
    let new_manifest = !manifest_path.exists();
    let mut manifest = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&manifest_path)?;
    if new_manifest {
        writeln!(manifest, "phone_path\tlocal_path\tsize\tsha256\tmodified_unix")?;
    }

    let mut report = Report {
        manifest: manifest_path,
        ..Default::default()
    };
    for (i, e) in entries.iter().enumerate() {
        if cancel.is_cancelled() {
            report.cancelled = true;
            break;
        }
        if let Some((size, local)) = previous.get(&e.remote) {
            let have = join(dest, local)
                .metadata()
                .map(|m| m.len() == e.size)
                .unwrap_or(false);
            if *size == e.size && have {
                report.already_had += 1;
                continue;
            }
        }
        let rel = unique(dest, &relative_path(e, opts.layout), &taken);
        on_event(Event::Copying {
            index: i + 1,
            total: entries.len(),
            path: e.remote.clone(),
        });
        match copy_one(&mut afc, e, &join(dest, &rel)).await {
            Ok(hash) => {
                writeln!(
                    manifest,
                    "{}\t{}\t{}\t{}\t{}",
                    e.remote, rel, e.size, hash, e.modified
                )?;
                manifest.flush()?;
                taken.insert(rel);
                report.copied += 1;
            }
            Err(err) => {
                on_event(Event::Failed {
                    path: e.remote.clone(),
                    error: format!("{err:#}"),
                });
                report.failed.push(e.remote.clone());
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(remote: &str) -> Entry {
        Entry {
            remote: remote.into(),
            size: 1,
            modified: 0,
            created: (2026, 3),
        }
    }

    #[test]
    fn manifest_round_trip() {
        let dir = std::env::temp_dir().join(format!("ibackup-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(MANIFEST);
        std::fs::write(
            &p,
            "phone_path\tlocal_path\tsize\tsha256\tmodified_unix\n\
             /DCIM/100APPLE/IMG_0001.HEIC\t2026/2026-03/IMG_0001.HEIC\t123\tabc\t1700000000\n\
             /DCIM/a,b.MOV\tDCIM/a,b.MOV\t9\tdef\t1\n",
        )
        .unwrap();
        let m = load_manifest(&p);
        assert_eq!(
            m.get("/DCIM/100APPLE/IMG_0001.HEIC"),
            Some(&(123, "2026/2026-03/IMG_0001.HEIC".to_string()))
        );
        assert_eq!(m.get("/DCIM/a,b.MOV"), Some(&(9, "DCIM/a,b.MOV".to_string())));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn layouts() {
        let e = entry("/DCIM/100APPLE/IMG_0001.HEIC");
        assert_eq!(
            relative_path(&e, Layout::AsOnIphone),
            "DCIM/100APPLE/IMG_0001.HEIC"
        );
        assert_eq!(relative_path(&e, Layout::ByMonth), "2026/2026-03/IMG_0001.HEIC");
        assert_eq!(
            join(Path::new("out"), "2026/2026-03/IMG_0001.HEIC"),
            Path::new("out")
                .join("2026")
                .join("2026-03")
                .join("IMG_0001.HEIC")
        );
    }

    #[test]
    fn same_name_gets_a_suffix() {
        let mut taken = std::collections::HashSet::new();
        let dest = Path::new("/nonexistent-ibackup-test");
        taken.insert("2026/2026-03/IMG_0001.HEIC".to_string());
        assert_eq!(
            unique(dest, "2026/2026-03/IMG_0001.HEIC", &taken),
            "2026/2026-03/IMG_0001 (2).HEIC"
        );
        taken.insert("2026/2026-03/IMG_0001 (2).HEIC".to_string());
        assert_eq!(
            unique(dest, "2026/2026-03/IMG_0001.HEIC", &taken),
            "2026/2026-03/IMG_0001 (3).HEIC"
        );
    }

    #[test]
    fn kind_filter() {
        assert!(Kinds::Photos.wants("/DCIM/100APPLE/IMG_0001.HEIC"));
        assert!(Kinds::Photos.wants("/DCIM/100APPLE/IMG_0001.AAE"));
        assert!(!Kinds::Photos.wants("/DCIM/100APPLE/IMG_0002.MOV"));
        assert!(Kinds::Videos.wants("/DCIM/100APPLE/IMG_0002.MOV"));
        assert!(Kinds::All.wants("/DCIM/100APPLE/whatever.xyz"));
    }
}
