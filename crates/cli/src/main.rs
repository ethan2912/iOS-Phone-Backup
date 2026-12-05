//! Command-line front end for ibackup.

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use ibackup_core::{backup, categories, device, human_bytes, photos, Cancel};
use std::{
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Parser)]
#[command(
    name = "ibackup",
    version,
    about = "Copy iPhone photos and videos to this PC over USB, offline. Full encrypted backup is also available."
)]
struct Cli {
    /// Device UDID, only needed when more than one iPhone is plugged in
    #[arg(long, global = true)]
    udid: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List connected iPhones
    Devices,
    /// Copy photos and videos into DIR as normal files, verified with SHA-256
    Photos {
        dir: PathBuf,
        /// What to copy: all (complete), photos (smaller and faster), videos (frees the most space)
        #[arg(long, value_enum, default_value_t = What::All)]
        only: What,
        /// Keep the iPhone's DCIM folders (exact mirror) instead of year/month folders (easy to browse)
        #[arg(long)]
        as_on_iphone: bool,
        /// Also sort into category folders (camera, screenshots, saved images...) in DIR-Sorted,
        /// using hard links so no extra space is used
        #[arg(long)]
        sort: bool,
    },
    /// Sort an earlier export (EXPORT_DIR) into category folders in SORTED_DIR
    /// (default: EXPORT_DIR-Sorted). Uses hard links: no extra space, but edits show in both.
    Sort {
        export_dir: PathBuf,
        sorted_dir: Option<PathBuf>,
    },
    /// (Advanced) Turn on backup encryption by setting a backup password
    EncryptOn,
    /// (Advanced) Make a full encrypted backup in Apple's format into DIR (DIR/<UDID>/ is created)
    Backup {
        dir: PathBuf,
        /// Allow an unencrypted backup (it then leaves out passwords, Health and Wi-Fi data)
        #[arg(long)]
        allow_unencrypted: bool,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum What {
    All,
    Photos,
    Videos,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Devices => {
            let list = device::list().await?;
            if list.is_empty() {
                println!("No iPhone found over USB.");
            }
            for d in list {
                println!("{}\n  UDID: {}", d.label(), d.udid);
                match d.problem {
                    Some(p) => println!("  Not usable yet: {p}"),
                    None => println!(
                        "  Backup encryption: {}",
                        if d.backup_encrypted {
                            "ON"
                        } else {
                            "OFF (run `ibackup encrypt-on`)"
                        }
                    ),
                }
            }
        }
        Command::EncryptOn => {
            let dev = device::pick(cli.udid.as_deref()).await?;
            println!("Choose a backup password. Write it down somewhere safe: without it the backup");
            println!("cannot be restored or read, and nobody (including Apple) can recover it.");
            let p1 = rpassword::prompt_password("Backup password: ")?;
            let p2 = rpassword::prompt_password("Type it again: ")?;
            if p1 != p2 {
                bail!("The two passwords do not match.");
            }
            println!("Now unlock the iPhone. It will ask for its passcode to confirm.");
            backup::set_password(&dev, &p1).await?;
            println!("Backup encryption is ON.");
        }
        Command::Sort {
            export_dir,
            sorted_dir,
        } => {
            let sorted = sorted_dir.unwrap_or_else(|| categories::default_sorted_dir(&export_dir));
            sort_cmd(&export_dir, &sorted)?;
        }
        Command::Backup {
            dir,
            allow_unencrypted,
        } => {
            let dev = device::pick(cli.udid.as_deref()).await?;
            println!("Backing up {} into {}.", dev.udid, dir.join(&dev.udid).display());
            println!("Keep the iPhone unlocked and plugged in. A first backup can take a long time.");
            let started = Instant::now();
            let last = Mutex::new(None::<Instant>);
            let on_progress = |p: backup::Progress| {
                let mut last = last.lock().unwrap();
                if last.is_some_and(|t| t.elapsed() < Duration::from_millis(500)) {
                    return;
                }
                *last = Some(Instant::now());
                let pct = p.percent.map_or("...".into(), |v| format!("{v:.1}%"));
                eprint!(
                    "\r  {pct}  {} received  ({} min)      ",
                    human_bytes(p.bytes),
                    started.elapsed().as_secs() / 60
                );
            };
            let out = backup::run(&dev, &dir, allow_unencrypted, &on_progress).await;
            eprintln!();
            println!("Backup complete: {}", out?.display());
        }
        Command::Photos {
            dir,
            only,
            as_on_iphone,
            sort,
        } => {
            let opts = photos::Options {
                kinds: match only {
                    What::All => photos::Kinds::All,
                    What::Photos => photos::Kinds::Photos,
                    What::Videos => photos::Kinds::Videos,
                },
                layout: if as_on_iphone {
                    photos::Layout::AsOnIphone
                } else {
                    photos::Layout::ByMonth
                },
            };
            let dev = device::pick(cli.udid.as_deref()).await?;
            println!("Listing the camera roll...");
            let mut on_event = |e: photos::Event| match e {
                photos::Event::Found { files, bytes } => {
                    println!("{files} files, {} on the iPhone.", human_bytes(bytes))
                }
                photos::Event::Copying { index, total, path } => {
                    eprint!("\r  [{index}/{total}] {path}            ")
                }
                photos::Event::Failed { path, error } => eprintln!("\n  FAILED {path}: {error}"),
            };
            let r = photos::run(&dev, &dir, opts, &Cancel::new(), &mut on_event).await?;
            eprintln!();
            println!(
                "Copied {}, already had {}, failed {}.",
                r.copied,
                r.already_had,
                r.failed.len()
            );
            println!("Checksums are in {}", r.manifest.display());
            if !r.failed.is_empty() {
                bail!(
                    "{} files failed. Run the same command again to retry only those.",
                    r.failed.len()
                );
            }
            if sort {
                sort_cmd(&dir, &categories::default_sorted_dir(&dir))?;
            }
        }
    }
    Ok(())
}

fn sort_cmd(export_dir: &std::path::Path, sorted_dir: &std::path::Path) -> Result<()> {
    println!("Sorting by category into {} ...", sorted_dir.display());
    let mut on_event = |e: categories::Event| match e {
        categories::Event::Sorting { index, total, path } => {
            eprint!("\r  [{index}/{total}] {path}            ")
        }
        categories::Event::Failed { path, error } => eprintln!("\n  FAILED {path}: {error}"),
    };
    let r = categories::run(export_dir, sorted_dir, &mut on_event)?;
    eprintln!();
    for (cat, n) in &r.counts {
        println!("  {}: {n}", cat.folder());
    }
    println!(
        "Sorted {} new files ({} hard links, {} copies), {} already sorted. List: {}",
        r.linked + r.copied,
        r.linked,
        r.copied,
        r.already_sorted,
        r.list.display()
    );
    println!("Note: {}", categories::HARD_LINK_NOTE);
    Ok(())
}
