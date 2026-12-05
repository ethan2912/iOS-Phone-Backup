//! Sorts an existing export into category folders, such as camera photos, screenshots and
//! saved images, each with year and month subfolders.
//!
//! It works only on files already on the PC, so the iPhone does not need to be connected.
//! Files are added with hard links where possible: the same file appears in both folders
//! without using extra disk space. Where hard links are not possible (for example, a
//! different drive), the file is copied instead.

use crate::photos::MANIFEST;
use anyhow::{bail, Context, Result};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom, Write as _},
    path::{Path, PathBuf},
};

/// Name of the list written into the sorted folder, saying where each file went.
pub const LIST: &str = "categories.csv";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    CameraPhotos,
    CameraVideos,
    LivePhotoClips,
    Screenshots,
    ScreenRecordingsAndSavedVideos,
    SavedImages,
    CameraRaw,
    EditData,
    Other,
}

impl Category {
    pub fn folder(self) -> &'static str {
        match self {
            Category::CameraPhotos => "Camera Photos",
            Category::CameraVideos => "Camera Videos",
            Category::LivePhotoClips => "Live Photo Clips",
            Category::Screenshots => "Screenshots",
            Category::ScreenRecordingsAndSavedVideos => "Screen Recordings and Saved Videos",
            Category::SavedImages => "Saved and Downloaded Images",
            Category::CameraRaw => "Camera RAW",
            Category::EditData => "Photo Edit Data (AAE)",
            Category::Other => "Other",
        }
    }
}

/// What the option does for people, shown next to it in the app.
pub const BENEFIT: &str = "Also makes a second folder sorted into Camera Photos, Screenshots, \
     Saved and Downloaded Images (WhatsApp, web), Videos and more, so the photos you took are \
     not mixed up with everything else. Uses no extra disk space.";

/// The caveat that comes with hard links, shown next to the option.
pub const HARD_LINK_NOTE: &str = "Both folders share the same files on disk. Editing a photo in place \
     changes it in both folders. Deleting it from one folder keeps it in the other.";

/// Events reported while sorting.
#[derive(Clone, Debug)]
pub enum Event {
    Sorting {
        index: usize,
        total: usize,
        path: String,
    },
    Failed {
        path: String,
        error: String,
    },
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub counts: Vec<(Category, usize)>,
    pub linked: usize,
    pub copied: usize,
    pub already_sorted: usize,
    pub failed: Vec<String>,
    pub list: PathBuf,
}

const PHOTO: &[&str] = &["heic", "heif", "jpg", "jpeg", "png", "gif", "tif", "tiff", "webp"];
const VIDEO: &[&str] = &["mov", "mp4", "m4v", "hevc", "avi", "3gp"];

fn ext(path: &str) -> String {
    path.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

fn stem(path: &str) -> &str {
    path.rsplit_once('.').map_or(path, |(s, _)| s)
}

/// Facts read from a photo's EXIF data.
#[derive(Default)]
struct PhotoInfo {
    apple_camera: bool,
    screenshot: bool,
    /// `(year, month)` the photo was taken, if recorded.
    taken: Option<(i32, u32)>,
}

fn photo_info(path: &Path) -> PhotoInfo {
    let mut info = PhotoInfo::default();
    let Ok(file) = File::open(path) else { return info };
    let Ok(exif) = exif::Reader::new().read_from_container(&mut BufReader::new(file)) else {
        return info;
    };
    let text = |tag| {
        exif.get_field(tag, exif::In::PRIMARY)
            .map(|f| f.display_value().to_string())
            .unwrap_or_default()
    };
    let make = text(exif::Tag::Make);
    let model = text(exif::Tag::Model);
    info.apple_camera = make.contains("Apple") || model.contains("iPhone");
    // iOS marks screenshots with the EXIF user comment "Screenshot".
    if let Some(f) = exif.get_field(exif::Tag::UserComment, exif::In::PRIMARY) {
        if let exif::Value::Undefined(bytes, _) = &f.value {
            info.screenshot = String::from_utf8_lossy(bytes).contains("Screenshot");
        }
    }
    let date = text(exif::Tag::DateTimeOriginal);
    let date = date.trim_matches('"');
    if let (Some(y), Some(m)) = (date.get(0..4), date.get(5..7)) {
        if let (Ok(y), Ok(m)) = (y.parse(), m.parse()) {
            if y > 1990 && (1..=12).contains(&m) {
                info.taken = Some((y, m));
            }
        }
    }
    info
}

/// Whether a QuickTime/MP4 video carries Apple's camera metadata
/// (`com.apple.quicktime.make`). Videos recorded with the iPhone camera have it; screen
/// recordings and videos saved from apps or the web usually do not.
fn video_from_camera(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else { return false };
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return false;
    };
    let mut pos = 0u64;
    // Walk the top-level boxes to find `moov`, which holds the metadata.
    while pos + 8 <= len {
        let mut head = [0u8; 16];
        if f.seek(SeekFrom::Start(pos)).is_err() || f.read_exact(&mut head[..8]).is_err() {
            return false;
        }
        let mut size = u32::from_be_bytes(head[0..4].try_into().unwrap()) as u64;
        let kind: [u8; 4] = head[4..8].try_into().unwrap();
        let mut header = 8;
        if size == 1 {
            if f.read_exact(&mut head[8..16]).is_err() {
                return false;
            }
            size = u64::from_be_bytes(head[8..16].try_into().unwrap());
            header = 16;
        } else if size == 0 {
            size = len - pos;
        }
        if size < header {
            return false;
        }
        if &kind == b"moov" {
            // The moov box is small (metadata only); cap it to be safe.
            let body = (size - header).min(64 << 20) as usize;
            let mut buf = vec![0u8; body];
            if f.read_exact(&mut buf).is_err() {
                return false;
            }
            return contains(&buf, b"com.apple.quicktime.make");
        }
        pos += size;
    }
    false
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// `(year, month)` from a file's modified time, which the export set from the iPhone.
fn file_month(path: &Path) -> (i32, u32) {
    use chrono::{DateTime, Datelike, Local};
    let t = path.metadata().and_then(|m| m.modified()).ok();
    let d: DateTime<Local> = t.map(Into::into).unwrap_or_else(Local::now);
    (d.year(), d.month())
}

struct Item {
    phone: String,
    local: String,
}

fn read_manifest(export_dir: &Path) -> Result<Vec<Item>> {
    let path = export_dir.join(MANIFEST);
    let text = std::fs::read_to_string(&path).with_context(|| {
        format!(
            "{} not found. Pick the folder you copied photos into with ibackup.",
            path.display()
        )
    })?;
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if let [phone, local, ..] = cols[..] {
            // A later line for the same phone file replaces an earlier one.
            if seen.insert(phone.to_string()) {
                items.push(Item {
                    phone: phone.into(),
                    local: local.into(),
                });
            } else if let Some(i) = items.iter_mut().find(|i| i.phone == phone) {
                i.local = local.into();
            }
        }
    }
    Ok(items)
}

/// `(year, month)` from a year/month export path such as `2026/2026-03/IMG_0001.HEIC`.
fn month_from_local(local: &str) -> Option<(i32, u32)> {
    let mut parts = local.split('/');
    let (y, ym) = (parts.next()?, parts.next()?);
    let (y2, m) = ym.split_once('-')?;
    let (y, m): (i32, u32) = (y.parse().ok()?, m.parse().ok()?);
    (y2 == y.to_string() && (1..=12).contains(&m)).then_some((y, m))
}

fn classify(item: &Item, file: &Path, still_stems: &HashSet<String>) -> (Category, (i32, u32)) {
    let e = ext(&item.phone);
    let file_month = |file: &Path| month_from_local(&item.local).unwrap_or_else(|| file_month(file));
    if e == "aae" {
        return (Category::EditData, file_month(file));
    }
    if e == "dng" {
        return (Category::CameraRaw, file_month(file));
    }
    if PHOTO.contains(&e.as_str()) {
        let info = photo_info(file);
        let month = info.taken.unwrap_or_else(|| file_month(file));
        let cat = if info.screenshot {
            Category::Screenshots
        } else if info.apple_camera {
            Category::CameraPhotos
        } else {
            Category::SavedImages
        };
        return (cat, month);
    }
    if VIDEO.contains(&e.as_str()) {
        let cat = if still_stems.contains(stem(&item.phone)) {
            Category::LivePhotoClips
        } else if video_from_camera(file) {
            Category::CameraVideos
        } else {
            Category::ScreenRecordingsAndSavedVideos
        };
        return (cat, file_month(file));
    }
    (Category::Other, file_month(file))
}

/// Adds `file` at `target` with a hard link, or a copy if a link is not possible.
/// Returns true for a link.
fn link_or_copy(file: &Path, target: &Path) -> Result<bool> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::hard_link(file, target).is_ok() {
        return Ok(true);
    }
    let mut part = target.as_os_str().to_owned();
    part.push(".part");
    std::fs::copy(file, &part)?;
    std::fs::rename(&part, target)?;
    Ok(false)
}

fn csv(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Sorts the files of an earlier export (`export_dir`, which holds `manifest.tsv`) into
/// category folders under `sorted_dir`. Running it again only adds new files.
pub fn run(export_dir: &Path, sorted_dir: &Path, on_event: &mut (dyn FnMut(Event) + Send)) -> Result<Report> {
    let items = read_manifest(export_dir)?;
    if sorted_dir.starts_with(export_dir) {
        bail!("Choose a sorted folder outside the export folder.");
    }
    std::fs::create_dir_all(sorted_dir).with_context(|| format!("Cannot create {}", sorted_dir.display()))?;

    // Photos that can have a Live Photo clip next to them: same folder and name on the phone.
    let still_stems: HashSet<String> = items
        .iter()
        .filter(|i| matches!(ext(&i.phone).as_str(), "heic" | "heif" | "jpg" | "jpeg"))
        .map(|i| stem(&i.phone).to_string())
        .collect();

    let list_path = sorted_dir.join(LIST);
    let mut done: HashMap<String, String> = HashMap::new();
    if let Ok(text) = std::fs::read_to_string(&list_path) {
        for line in text.lines().skip(1) {
            // phone_path is first and never contains a comma-quote mix in practice; parse simply.
            if let Some((phone, rest)) = line.split_once(',') {
                done.insert(phone.trim_matches('"').to_string(), rest.to_string());
            }
        }
    }
    let new_list = !list_path.exists();
    let mut list = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&list_path)?;
    if new_list {
        writeln!(list, "phone_path,category,sorted_path,how")?;
    }

    let mut report = Report {
        list: list_path,
        ..Default::default()
    };
    let mut counts: HashMap<Category, usize> = HashMap::new();
    let total = items.len();
    for (i, item) in items.iter().enumerate() {
        if done.contains_key(&item.phone) {
            report.already_sorted += 1;
            continue;
        }
        let mut file = export_dir.to_path_buf();
        file.extend(item.local.split('/'));
        if !file.exists() {
            continue;
        }
        on_event(Event::Sorting {
            index: i + 1,
            total,
            path: item.phone.clone(),
        });
        let (cat, (y, m)) = classify(item, &file, &still_stems);
        let name = item.local.rsplit('/').next().unwrap_or(&item.local);
        let base = format!("{}/{y}/{y}-{m:02}/{name}", cat.folder());
        let rel = (1..)
            .map(|n| {
                if n == 1 {
                    base.clone()
                } else {
                    match base.rsplit_once('.') {
                        Some((s, e)) => format!("{s} ({n}).{e}"),
                        None => format!("{base} ({n})"),
                    }
                }
            })
            .find(|r| {
                let mut p = sorted_dir.to_path_buf();
                p.extend(r.split('/'));
                !p.exists()
            })
            .unwrap();
        let mut target = sorted_dir.to_path_buf();
        target.extend(rel.split('/'));
        match link_or_copy(&file, &target) {
            Ok(linked) => {
                if linked {
                    report.linked += 1;
                } else {
                    report.copied += 1;
                }
                *counts.entry(cat).or_default() += 1;
                writeln!(
                    list,
                    "{},{},{},{}",
                    csv(&item.phone),
                    csv(cat.folder()),
                    csv(&rel),
                    if linked { "hard link" } else { "copy" }
                )?;
            }
            Err(err) => {
                on_event(Event::Failed {
                    path: item.phone.clone(),
                    error: format!("{err:#}"),
                });
                report.failed.push(item.phone.clone());
            }
        }
    }
    list.flush()?;
    let mut counts: Vec<_> = counts.into_iter().collect();
    counts.sort_by_key(|(c, _)| c.folder());
    report.counts = counts;
    Ok(report)
}

/// The usual sorted folder next to an export folder: `D:\iPhonePhotos` -> `D:\iPhonePhotos-Sorted`.
pub fn default_sorted_dir(export_dir: &Path) -> PathBuf {
    let mut name = export_dir
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "iPhonePhotos".into());
    name.push("-Sorted");
    export_dir.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal QuickTime file: ftyp, then moov containing `meta_key`.
    fn fake_mov(meta_key: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend(16u32.to_be_bytes());
        v.extend(b"ftypqt  \0\0\0\0");
        let body = [b"....".as_slice(), meta_key].concat();
        v.extend(((8 + body.len()) as u32).to_be_bytes());
        v.extend(b"moov");
        v.extend(body);
        v
    }

    #[test]
    fn sorts_an_export() {
        let root = std::env::temp_dir().join(format!("ibackup-cat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let export = root.join("export");
        let sorted = root.join("sorted");
        let dir = export.join("2026").join("2026-03");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("IMG_0001.HEIC"), b"not really a heic").unwrap();
        std::fs::write(dir.join("IMG_0001.MOV"), fake_mov(b"")).unwrap();
        std::fs::write(dir.join("IMG_0002.MOV"), fake_mov(b"com.apple.quicktime.make")).unwrap();
        std::fs::write(dir.join("RPReplay.MP4"), fake_mov(b"")).unwrap();
        std::fs::write(dir.join("IMG_0001.AAE"), b"<plist/>").unwrap();
        std::fs::write(
            export.join(MANIFEST),
            "phone_path\tlocal_path\tsize\tsha256\tmodified_unix\n\
             /DCIM/100APPLE/IMG_0001.HEIC\t2026/2026-03/IMG_0001.HEIC\t1\tx\t0\n\
             /DCIM/100APPLE/IMG_0001.MOV\t2026/2026-03/IMG_0001.MOV\t1\tx\t0\n\
             /DCIM/100APPLE/IMG_0002.MOV\t2026/2026-03/IMG_0002.MOV\t1\tx\t0\n\
             /DCIM/100APPLE/RPReplay.MP4\t2026/2026-03/RPReplay.MP4\t1\tx\t0\n\
             /DCIM/100APPLE/IMG_0001.AAE\t2026/2026-03/IMG_0001.AAE\t1\tx\t0\n",
        )
        .unwrap();

        let r = run(&export, &sorted, &mut |_| {}).unwrap();
        assert_eq!(r.linked + r.copied, 5);
        let has = |cat: &str, name: &str| {
            walk(&sorted.join(cat))
                .iter()
                .any(|p| p.file_name().unwrap() == name)
        };
        assert!(has("Live Photo Clips", "IMG_0001.MOV"));
        assert!(has("Camera Videos", "IMG_0002.MOV"));
        assert!(has("Screen Recordings and Saved Videos", "RPReplay.MP4"));
        assert!(has("Photo Edit Data (AAE)", "IMG_0001.AAE"));
        // No EXIF at all: treated as saved/downloaded.
        assert!(has("Saved and Downloaded Images", "IMG_0001.HEIC"));

        // Running again adds nothing.
        let r2 = run(&export, &sorted, &mut |_| {}).unwrap();
        assert_eq!(r2.already_sorted, 5);
        assert_eq!(r2.linked + r2.copied, 0);
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    out.extend(walk(&p));
                } else {
                    out.push(p);
                }
            }
        }
        out
    }

    /// A tiny JPEG carrying only an EXIF block with the given fields.
    fn fake_jpeg(make: Option<&str>, comment: Option<&str>, taken: &str) -> Vec<u8> {
        use exif::{Field, In, Tag, Value};
        let mut fields = vec![Field {
            tag: Tag::DateTimeOriginal,
            ifd_num: In::PRIMARY,
            value: Value::Ascii(vec![taken.as_bytes().to_vec()]),
        }];
        if let Some(m) = make {
            fields.push(Field {
                tag: Tag::Make,
                ifd_num: In::PRIMARY,
                value: Value::Ascii(vec![m.as_bytes().to_vec()]),
            });
        }
        if let Some(c) = comment {
            let mut v = b"ASCII\0\0\0".to_vec();
            v.extend(c.as_bytes());
            fields.push(Field {
                tag: Tag::UserComment,
                ifd_num: In::PRIMARY,
                value: Value::Undefined(v, 0),
            });
        }
        let mut w = exif::experimental::Writer::new();
        for f in &fields {
            w.push_field(f);
        }
        let mut tiff = std::io::Cursor::new(Vec::new());
        w.write(&mut tiff, false).unwrap();
        let tiff = tiff.into_inner();
        let mut j = vec![0xFF, 0xD8, 0xFF, 0xE1];
        j.extend(((tiff.len() + 8) as u16).to_be_bytes());
        j.extend(b"Exif\0\0");
        j.extend(tiff);
        j.extend([0xFF, 0xD9]);
        j
    }

    #[test]
    fn reads_exif_categories() {
        let root = std::env::temp_dir().join(format!("ibackup-exif-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let cam = root.join("cam.jpg");
        let shot = root.join("shot.jpg");
        let saved = root.join("saved.jpg");
        std::fs::write(&cam, fake_jpeg(Some("Apple"), None, "2025:07:14 10:00:00")).unwrap();
        std::fs::write(&shot, fake_jpeg(None, Some("Screenshot"), "2024:01:02 10:00:00")).unwrap();
        std::fs::write(&saved, fake_jpeg(None, None, "2023:12:31 10:00:00")).unwrap();
        let none = HashSet::new();
        let item = |p: &str| Item {
            phone: format!("/DCIM/100APPLE/{p}"),
            local: p.into(),
        };
        assert_eq!(
            classify(&item("cam.jpg"), &cam, &none),
            (Category::CameraPhotos, (2025, 7))
        );
        assert_eq!(
            classify(&item("shot.jpg"), &shot, &none),
            (Category::Screenshots, (2024, 1))
        );
        assert_eq!(
            classify(&item("saved.jpg"), &saved, &none),
            (Category::SavedImages, (2023, 12))
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn month_from_export_path() {
        assert_eq!(month_from_local("2026/2026-03/IMG_0001.HEIC"), Some((2026, 3)));
        assert_eq!(month_from_local("DCIM/100APPLE/IMG_0001.HEIC"), None);
    }

    #[test]
    fn default_folder_name() {
        assert_eq!(
            default_sorted_dir(Path::new("/x/iPhonePhotos")),
            Path::new("/x/iPhonePhotos-Sorted")
        );
    }
}
