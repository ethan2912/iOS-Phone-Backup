//! Desktop front end for ibackup, built with egui.
//!
//! The window stays responsive because every phone job runs on a background Tokio runtime
//! and reports back through a channel.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use eframe::egui;
use ibackup_core::{backup, categories, device, human_bytes, photos, Cancel, DeviceSummary};
use std::{
    path::PathBuf,
    sync::mpsc::{channel, Receiver, Sender},
};

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ibackup")
            .with_inner_size([680.0, 780.0])
            .with_min_inner_size([480.0, 420.0]),
        ..Default::default()
    };
    eframe::run_native(
        "ibackup",
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc.egui_ctx.clone())))),
    )
}

/// Messages from background jobs to the window.
enum Msg {
    Devices(Result<Vec<DeviceSummary>, String>),
    Status(String),
    Progress(Option<f32>),
    Log(String),
    Done(Result<String, String>),
}

#[derive(PartialEq)]
enum Job {
    Idle,
    Encrypt,
    Backup,
    Photos,
}

struct App {
    ctx: egui::Context,
    rt: tokio::runtime::Runtime,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,

    devices: Vec<DeviceSummary>,
    device_error: Option<String>,
    selected: Option<String>,

    backup_dir: Option<PathBuf>,
    photos_dir: Option<PathBuf>,
    opts: photos::Options,
    sort_by_category: bool,
    pw1: String,
    pw2: String,

    job: Job,
    cancel: Cancel,
    handle: Option<tokio::task::JoinHandle<()>>,
    status: String,
    progress: Option<f32>,
    log: Vec<String>,
}

impl App {
    fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = channel();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("failed to start the background runtime");
        let mut app = Self {
            ctx,
            rt,
            tx,
            rx,
            devices: Vec::new(),
            device_error: None,
            selected: None,
            backup_dir: None,
            photos_dir: None,
            opts: photos::Options::default(),
            sort_by_category: true,
            pw1: String::new(),
            pw2: String::new(),
            job: Job::Idle,
            cancel: Cancel::new(),
            handle: None,
            status: "Ready".into(),
            progress: None,
            log: Vec::new(),
        };
        app.refresh();
        app
    }

    fn busy(&self) -> bool {
        self.job != Job::Idle
    }

    fn sender(&self) -> impl Fn(Msg) + Send + Sync + Clone + 'static {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        move |m| {
            let _ = tx.send(m);
            ctx.request_repaint();
        }
    }

    fn refresh(&mut self) {
        let send = self.sender();
        self.rt.spawn(async move {
            send(Msg::Devices(device::list().await.map_err(|e| e.to_string())));
        });
    }

    fn selected_device(&self) -> Option<&DeviceSummary> {
        let udid = self.selected.as_ref()?;
        self.devices.iter().find(|d| &d.udid == udid)
    }

    /// Starts a background job; the future reports its own progress and returns a final line.
    fn start<F>(&mut self, job: Job, title: &str, fut: F)
    where
        F: std::future::Future<Output = anyhow::Result<String>> + Send + 'static,
    {
        self.job = job;
        self.progress = None;
        self.status = title.to_string();
        self.log.push(title.to_string());
        let send = self.sender();
        self.handle = Some(self.rt.spawn(async move {
            send(Msg::Done(fut.await.map_err(|e| format!("{e:#}"))));
        }));
    }

    fn start_encrypt(&mut self) {
        let udid = self.selected.clone();
        let pw = std::mem::take(&mut self.pw1);
        self.pw2.clear();
        self.start(
            Job::Encrypt,
            "Setting backup password. Unlock the iPhone and enter its passcode.",
            async move {
                let dev = device::pick(udid.as_deref()).await?;
                backup::set_password(&dev, &pw).await?;
                Ok("Backup encryption is ON.".into())
            },
        );
    }

    fn start_backup(&mut self, dir: PathBuf) {
        let udid = self.selected.clone();
        let send = self.sender();
        self.start(
            Job::Backup,
            "Backing up. Keep the iPhone unlocked and plugged in.",
            async move {
                let dev = device::pick(udid.as_deref()).await?;
                let on_progress = move |p: backup::Progress| {
                    send(Msg::Progress(p.percent.map(|v| (v / 100.0) as f32)));
                    send(Msg::Status(format!(
                        "Backing up: {} received",
                        human_bytes(p.bytes)
                    )));
                };
                let out = backup::run(&dev, &dir, false, &on_progress).await?;
                Ok(format!("Backup complete: {}", out.display()))
            },
        );
    }

    fn start_photos(&mut self, dir: PathBuf) {
        let udid = self.selected.clone();
        let send = self.sender();
        self.cancel = Cancel::new();
        let cancel = self.cancel.clone();
        let opts = self.opts;
        let sort = self.sort_by_category;
        self.start(Job::Photos, "Exporting photos and videos.", async move {
            let dev = device::pick(udid.as_deref()).await?;
            let mut on_event = |e: photos::Event| match e {
                photos::Event::Found { files, bytes } => send(Msg::Log(format!(
                    "{files} files, {} on the iPhone.",
                    human_bytes(bytes)
                ))),
                photos::Event::Copying { index, total, path } => {
                    send(Msg::Progress(Some(index as f32 / total.max(1) as f32)));
                    send(Msg::Status(format!("[{index}/{total}] {path}")));
                }
                photos::Event::Failed { path, error } => send(Msg::Log(format!("Failed {path}: {error}"))),
            };
            let r = photos::run(&dev, &dir, opts, &cancel, &mut on_event).await?;
            let mut line = format!(
                "Copied {}, already had {}, failed {}. Checksums: {}",
                r.copied,
                r.already_had,
                r.failed.len(),
                r.manifest.display()
            );
            if r.cancelled {
                line.push_str(" (stopped early; run again to continue)");
                return Ok(line);
            }
            if sort {
                send(Msg::Log(line));
                let sorted = categories::default_sorted_dir(&dir);
                send(Msg::Status(format!(
                    "Sorting by category into {}",
                    sorted.display()
                )));
                let send2 = send.clone();
                let r = tokio::task::spawn_blocking(move || {
                    let mut on_event = |e: categories::Event| match e {
                        categories::Event::Sorting { index, total, .. } => {
                            send2(Msg::Progress(Some(index as f32 / total.max(1) as f32)))
                        }
                        categories::Event::Failed { path, error } => {
                            send2(Msg::Log(format!("Could not sort {path}: {error}")))
                        }
                    };
                    categories::run(&dir, &sorted, &mut on_event)
                })
                .await??;
                for (cat, n) in &r.counts {
                    send(Msg::Log(format!("  {}: {n}", cat.folder())));
                }
                line = format!(
                    "Done. Sorted {} new files into {} ({} without extra space, {} copied).",
                    r.linked + r.copied,
                    r.list.parent().unwrap_or(&r.list).display(),
                    r.linked,
                    r.copied
                );
            }
            Ok(line)
        });
    }

    fn stop(&mut self) {
        match self.job {
            // Photo export stops cleanly after the current file.
            Job::Photos => {
                self.cancel.cancel();
                self.status = "Stopping after the current file...".into();
            }
            // A backup has no clean stopping point, so it is aborted.
            Job::Backup => {
                if let Some(h) = self.handle.take() {
                    h.abort();
                }
                self.job = Job::Idle;
                self.progress = None;
                self.status = "Backup stopped. The partial backup is not usable.".into();
                self.log.push(self.status.clone());
            }
            Job::Encrypt | Job::Idle => {}
        }
    }

    fn drain(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Devices(Ok(list)) => {
                    self.device_error = None;
                    if self
                        .selected
                        .as_ref()
                        .is_none_or(|u| !list.iter().any(|d| &d.udid == u))
                    {
                        self.selected = list.first().map(|d| d.udid.clone());
                    }
                    self.devices = list;
                }
                Msg::Devices(Err(e)) => {
                    self.devices.clear();
                    self.selected = None;
                    self.device_error = Some(e);
                }
                // Ignore late updates from a job that was aborted.
                Msg::Status(_) | Msg::Progress(_) if !self.busy() => {}
                Msg::Status(s) => self.status = s,
                Msg::Progress(p) => self.progress = p,
                Msg::Log(s) => self.log.push(s),
                Msg::Done(r) => {
                    self.job = Job::Idle;
                    self.handle = None;
                    self.progress = None;
                    let line = r.unwrap_or_else(|e| format!("Error: {e}"));
                    self.status = line.clone();
                    self.log.push(line);
                    self.refresh();
                }
            }
        }
    }

    /// A radio button with its benefit shown underneath, so people see why they'd pick it.
    fn choice<T: PartialEq + Copy>(ui: &mut egui::Ui, value: &mut T, option: T, title: &str, benefit: &str) {
        ui.radio_value(value, option, title);
        ui.indent(title, |ui| {
            ui.small(benefit);
        });
    }

    fn folder_row(ui: &mut egui::Ui, dir: &mut Option<PathBuf>, enabled: bool) {
        ui.horizontal(|ui| {
            ui.label("Folder:");
            let shown = dir
                .as_ref()
                .map_or("(not chosen)".to_string(), |d| d.display().to_string());
            ui.monospace(shown);
            if ui.add_enabled(enabled, egui::Button::new("Choose...")).clicked() {
                if let Some(p) = rfd::FileDialog::new().pick_folder() {
                    *dir = Some(p);
                }
            }
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drain();
        let busy = self.busy();
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("iPhone photos and videos");
            ui.label("Everything stays on this PC. Nothing is sent over the internet.");
            ui.separator();

            // Device
            ui.horizontal(|ui| {
                ui.strong("iPhone:");
                if self.devices.is_empty() {
                    ui.label("none found");
                } else {
                    let current = self.selected_device().map(|d| d.label()).unwrap_or_default();
                    egui::ComboBox::from_id_salt("device")
                        .selected_text(current)
                        .show_ui(ui, |ui| {
                            for d in &self.devices {
                                ui.selectable_value(&mut self.selected, Some(d.udid.clone()), d.label());
                            }
                        });
                }
                if ui.add_enabled(!busy, egui::Button::new("Refresh")).clicked() {
                    self.refresh();
                }
            });
            let warn = ui.visuals().warn_fg_color;
            if let Some(e) = &self.device_error {
                ui.colored_label(warn, e);
            }
            let dev = self.selected_device().cloned();
            if let Some(p) = dev.as_ref().and_then(|d| d.problem.as_ref()) {
                ui.colored_label(warn, p);
            }
            let ready = !busy && dev.as_ref().is_some_and(|d| d.problem.is_none());
            ui.separator();

            // Photos and videos
            ui.strong("Copy photos and videos");
            ui.label(
                "Files are copied unchanged, in original quality, as normal files you can open right away.",
            );
            ui.add_space(4.0);
            ui.add_enabled_ui(!busy, |ui| {
                ui.label("What to copy:");
                for k in photos::Kinds::ALL {
                    Self::choice(ui, &mut self.opts.kinds, k, k.title(), k.benefit());
                }
                ui.add_space(4.0);
                ui.label("How to arrange them:");
                for l in photos::Layout::ALL {
                    Self::choice(ui, &mut self.opts.layout, l, l.title(), l.benefit());
                }
                ui.add_space(4.0);
                ui.label("Extra:");
                ui.checkbox(&mut self.sort_by_category, "Also sort by category");
                ui.indent("sort-by-category", |ui| {
                    ui.small(categories::BENEFIT);
                    if let Some(dir) = &self.photos_dir {
                        ui.small(format!(
                            "Sorted folder: {}",
                            categories::default_sorted_dir(dir).display()
                        ));
                    }
                    if self.sort_by_category {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            egui::RichText::new(categories::HARD_LINK_NOTE).small(),
                        );
                    }
                });
            });
            ui.add_space(4.0);
            Self::folder_row(ui, &mut self.photos_dir, !busy);
            if let (true, Some(dir)) = (ready, self.photos_dir.clone()) {
                if ui.button("Start copying").clicked() {
                    self.start_photos(dir);
                }
            } else {
                ui.add_enabled(false, egui::Button::new("Start copying"));
            }
            ui.separator();

            // Advanced: full encrypted backup
            egui::CollapsingHeader::new("Advanced: full encrypted backup")
                .default_open(false)
                .show(ui, |ui| {
                    ui.label(
                        "Benefit: saves everything (messages, contacts, app data, settings) so a new or \
                         repaired iPhone can be restored exactly as it was.",
                    );
                    ui.small(
                        "It is stored in Apple's own format, so you cannot browse photos inside it. \
                         Use the copy above for that.",
                    );
                    // Encryption
                    let encrypted = dev.as_ref().is_some_and(|d| d.backup_encrypted);
                    ui.strong("Backup encryption");
                    if encrypted {
                        ui.label("On. Backups include saved passwords, Health and Wi-Fi data.");
                    } else {
                        ui.label(
                            "Off. Choose a backup password. Write it down: without it the backup cannot \
                             be restored or read, and nobody can recover it.",
                        );
                        ui.horizontal(|ui| {
                            ui.label("Password");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.pw1)
                                    .password(true)
                                    .desired_width(160.0),
                            );
                            ui.label("Again");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.pw2)
                                    .password(true)
                                    .desired_width(160.0),
                            );
                        });
                        let long = self.pw1.chars().count() >= backup::MIN_PASSWORD_LEN;
                        let same = self.pw1 == self.pw2;
                        if !self.pw1.is_empty() && !long {
                            ui.small(format!("Use at least {} characters.", backup::MIN_PASSWORD_LEN));
                        } else if !self.pw2.is_empty() && !same {
                            ui.small("The two passwords do not match.");
                        }
                        if ui
                            .add_enabled(ready && long && same, egui::Button::new("Turn on encryption"))
                            .clicked()
                        {
                            self.start_encrypt();
                        }
                    }
                    ui.separator();

                    // Backup
                    ui.strong("Full backup");
                    Self::folder_row(ui, &mut self.backup_dir, !busy);
                    if let (true, Some(dir)) = (ready && encrypted, self.backup_dir.clone()) {
                        if ui.button("Back up now").clicked() {
                            self.start_backup(dir);
                        }
                    } else {
                        ui.add_enabled(false, egui::Button::new("Back up now"));
                    }
                });
            ui.separator();

            // Status
            ui.horizontal(|ui| {
                if self.busy() {
                    ui.spinner();
                }
                ui.label(&self.status);
                if matches!(self.job, Job::Backup | Job::Photos) && ui.button("Stop").clicked() {
                    self.stop();
                }
            });
            if let Some(p) = self.progress {
                ui.add(egui::ProgressBar::new(p).show_percentage());
            }
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .max_height(120.0)
                .show(ui, |ui| {
                    for line in &self.log {
                        ui.small(line);
                    }
                });
        });
    }
}
