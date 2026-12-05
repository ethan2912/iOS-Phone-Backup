# ibackup

[![CI](https://github.com/ethan2912/iOS-Phone-Backup/actions/workflows/ci.yml/badge.svg)](https://github.com/ethan2912/iOS-Phone-Backup/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
![Platforms](https://img.shields.io/badge/platform-Windows%20%7C%20Linux-lightgrey)
![Rust](https://img.shields.io/badge/rust-1.95%2B-orange)

**Copy your iPhone's photos and videos to your PC over USB. Offline, open source, no iPhone app.**

ibackup copies every photo and video from an iPhone to your PC as normal files you can open
right away, using only the USB cable. It can also make a full encrypted backup as an advanced option. It never talks to the internet, has no accounts and
no telemetry, and the whole codebase is small enough to read in an afternoon.

![ibackup desktop app](docs/screenshot.png)

> ibackup is an independent project. It is not affiliated with or endorsed by Apple Inc.
> iPhone is a trademark of Apple Inc.

## What it does

| Feature | What you get |
|---|---|
| **Photo and video copy** (main feature) | Your camera roll copied as ordinary files (`HEIC`, `JPG`, `MOV`, ...) in original quality, each verified with SHA-256 and listed in `manifest.tsv`. Re-running copies only new files. |
| **Full encrypted backup** (advanced) | The same backup the Apple Devices app makes, in Apple's format: messages, contacts, app data, and (because it is encrypted) saved passwords, Health and Wi-Fi data. The **phone** encrypts it with a password you choose. It can be restored to an iPhone but not browsed like normal files. |

Planned: optional JPG copies of HEIC photos.

## Export options

Each option shows its benefit in the app, so you can pick what suits you.

| Choice | Option | Benefit |
|---|---|---|
| What to copy | Photos and videos | Complete copy of the camera roll, including Live Photo clips |
| | Photos only | Much smaller and faster, since videos take most of the space |
| | Videos only | Frees the most space on the iPhone once copied |
| How to arrange | Year and month folders (default) | Easy to browse by date, e.g. `2026/2026-03/` |
| | Keep the iPhone's folders | Exact mirror (`DCIM/100APPLE/...`), handy for other photo tools |
| Extra | Also sort by category | A second folder (`<folder>-Sorted`) split into Camera Photos, Camera Videos, Live Photo Clips, Screenshots, Screen Recordings and Saved Videos, Saved and Downloaded Images (WhatsApp, web), Camera RAW and Photo Edit Data, each by year and month. Uses no extra space (hard links). |
| Advanced | Full encrypted backup | Restores a new or repaired iPhone exactly as it was (messages, contacts, app data). It's in Apple's format, so it can't be browsed. |

**How sorting by category decides:** photos with Apple camera EXIF data (Make "Apple") are
camera photos. Photos that iOS tagged as screenshots go to Screenshots, and everything else goes to saved and
downloaded images. Videos with Apple's camera metadata are camera videos, a video with the same
name as a photo is a Live Photo clip, and other videos are screen recordings or saved videos.
`categories.csv` lists where each file went. The two folders share the same files on disk
(NTFS hard links), so editing a photo in place changes it in both folders, and deleting it from one folder keeps
it in the other. If the sorted folder is on a different drive, the files are copied instead.

If two different photos have the same name in the same folder, the second one gets ` (2)` added instead of overwriting the first.

## Requirements

- **Windows 10/11:** the [Apple Devices](https://support.apple.com/118290) app
  from the Microsoft Store (or iTunes). ibackup uses its USB driver service; you don't need to keep the app open.
- **Linux:** `usbmuxd` (most distributions package it).
- The iPhone must be unlocked and you must tap **Trust** on it the first time it's connected.

## Download

Prebuilt Windows binaries are attached to each [release](https://github.com/ethan2912/iOS-Phone-Backup/releases),
with a `SHA256SUMS.txt` file so you can check the download. You can also build it yourself:

## Build from source

Install Rust from [rustup.rs](https://rustup.rs), then:

```sh
cargo build --release
```

This gives you two programs in `target/release/`:

- `ibackup-gui` (`.exe` on Windows): the desktop app
- `ibackup`: the command-line tool

## Command line

```sh
ibackup devices                  # phone name and iOS version
ibackup photos  D:\iPhonePhotos                 # everything, in year/month folders
ibackup photos  D:\iPhonePhotos --only photos   # photos only (or: videos)
ibackup photos  D:\iPhonePhotos --as-on-iphone  # keep the iPhone's DCIM folders
ibackup photos  D:\iPhonePhotos --sort          # also sort by category into D:\iPhonePhotos-Sorted
ibackup sort    D:\iPhonePhotos                 # sort an earlier export (no phone needed)

# Advanced: full encrypted backup
ibackup encrypt-on               # one time: choose a backup password (confirm with passcode on the phone)
ibackup backup  D:\iPhoneBackup  # full encrypted backup into D:\iPhoneBackup\<UDID>\
```

Use `--udid <UDID>` when more than one iPhone is connected.

## Good to know

- **Opening HEIC photos on Windows:** install the free "HEIF Image Extensions" from the
  Microsoft Store if Photos can't open them.
- **Keep your backup password safe** (full backup only). Without it the backup cannot be restored or read, and
  nobody can recover it. ibackup never stores it.
- **iCloud Photos with "Optimize iPhone Storage"** keeps full-quality originals in iCloud,
  not on the phone. To export originals, first switch to "Download and Keep Originals" and wait for the download to finish.
- Edited photos come with a matching `.AAE` file, and Live Photos come as a `.HEIC` plus a `.MOV`. That's expected.
- Backups use Apple's standard format, so you can restore them with the Apple Devices app.

## How it works

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for details.

```
crates/core   library: device discovery, photo export (AFC), category sorting, full backup (mobilebackup2)
crates/cli    command-line front end
crates/gui    desktop front end (egui)
```

The phone is reached through the USB multiplexer service (Apple Mobile Device Service on
Windows, `usbmuxd` on Linux), using the pairing the phone already trusts. Protocol work is
done by the open-source [`idevice`](https://github.com/jkcoxson/idevice) crate, which is
pinned to an exact version because its API changes between releases. EXIF data is read with
[`kamadak-exif`](https://github.com/kamadak/exif-rs).

## Contributing

Contributions are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md). To report a security issue,
see [SECURITY.md](SECURITY.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for
inclusion in this project by you, as defined in the Apache-2.0 license, shall be dual
licensed as above, without any additional terms or conditions.
