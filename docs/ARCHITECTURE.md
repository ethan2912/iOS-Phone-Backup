# Architecture

ibackup is a Cargo workspace with one library and two thin front ends.

```
crates/
  core/   ibackup-core: all phone and file logic, no printing, no UI
  cli/    ibackup: command line (clap)
  gui/    ibackup-gui: desktop app (egui / eframe)
```

## How the phone is reached

```
ibackup  ──►  usbmuxd / Apple Mobile Device Service  ──USB──►  iPhone
               (127.0.0.1:27015 on Windows,                    lockdownd
                /var/run/usbmuxd on Linux)                     ├─ AFC (camera roll files)
                                                               └─ mobilebackup2 (full backup)
```

- **Pairing.** ibackup reuses the pairing record created when the user taps *Trust* on the
  phone (read from the multiplexer service). It never creates or stores pairing records itself.
- **Protocols.** [`idevice`](https://github.com/jkcoxson/idevice) implements lockdown, AFC and
  mobilebackup2. It is pinned to an exact version (`=0.1.68`) because its API changes between
  0.1.x releases.

## Modules in `ibackup-core`

| Module | Responsibility |
|---|---|
| `device` | Find connected iPhones, open a paired lockdown session, read name, model and iOS version. |
| `photos` | Walk `/DCIM` over AFC, filter by kind, stream each file to `<name>.part` while hashing (SHA-256), verify the size and the on-disk hash, rename into place, and record it in `manifest.tsv`. |
| `categories` | Offline step: read `manifest.tsv`, classify each file (EXIF for photos, QuickTime `moov` metadata for videos, name pairing for Live Photos), then hard-link it (or copy it) into `<export>-Sorted/<Category>/<YYYY>/<YYYY-MM>/`. Writes `categories.csv`. |
| `backup` | Optional full backup via mobilebackup2 (the same format the Apple Devices app uses), including setting a backup password so the phone encrypts it. |

Long-running functions take a callback (`&mut dyn FnMut(Event)`) and, where it makes sense, a
`Cancel` flag. Front ends decide how to show progress.

## Data-safety invariants

1. **No network.** Nothing in the workspace opens an internet connection.
2. **No secrets at rest.** Backup passwords go straight to the phone and are never written.
3. **Atomic, verified writes.** Each file is written to a temporary `.part` file, verified, and then renamed.
4. **Never overwrite.** Name clashes get a ` (2)`, ` (3)`... suffix.
5. **Resumable.** `manifest.tsv` and `categories.csv` let a re-run skip completed work.

## Desktop app threading

The egui UI thread never blocks. Jobs run on a small Tokio runtime and send `Msg` values back
over a channel. Each message calls `request_repaint()`. Category sorting is blocking file I/O
and runs in `spawn_blocking`.
