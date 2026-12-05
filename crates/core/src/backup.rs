//! Full device backup through Apple's backup protocol (mobilebackup2), the same one the
//! Apple Devices app and iTunes use. The phone itself encrypts the data when a backup
//! password is set, so the PC never sees the password-protected items in plain form.

use crate::device::{self, Device};
use anyhow::{bail, Context, Result};
use idevice::{
    afc::{
        opcode::{AfcFopenMode, AfcLockOp},
        AfcClient,
    },
    mobilebackup2::{BackupDelegate, BackupProgress, DirEntryInfo, FsBackupDelegate, MobileBackup2Client},
    notification_proxy::NotificationProxyClient,
    IdeviceError, IdeviceService,
};
use std::{
    future::Future,
    io::{Read, Write},
    path::{Path, PathBuf},
    pin::Pin,
};

/// Progress of a running backup.
#[derive(Clone, Copy, Debug)]
pub struct Progress {
    /// 0.0 to 100.0, or `None` while the phone has not said yet.
    pub percent: Option<f64>,
    /// Bytes received so far.
    pub bytes: u64,
}

/// Minimum length enforced for new backup passwords.
pub const MIN_PASSWORD_LEN: usize = 8;

/// Writes files exactly like `FsBackupDelegate` and forwards progress to a callback.
struct Delegate<'a> {
    fs: FsBackupDelegate,
    on_progress: &'a (dyn Fn(Progress) + Send + Sync),
}

type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

impl BackupDelegate for Delegate<'_> {
    fn get_free_disk_space(&self, path: &Path) -> u64 {
        self.fs.get_free_disk_space(path)
    }
    fn on_progress(&self, p: BackupProgress) {
        (self.on_progress)(Progress {
            percent: (p.overall_progress >= 0.0).then_some(p.overall_progress),
            bytes: p.session_bytes_done,
        });
    }
    fn open_file_read<'a>(&'a self, path: &'a Path) -> Fut<'a, Result<Box<dyn Read + Send>, IdeviceError>> {
        self.fs.open_file_read(path)
    }
    fn create_file_write<'a>(
        &'a self,
        path: &'a Path,
    ) -> Fut<'a, Result<Box<dyn Write + Send>, IdeviceError>> {
        self.fs.create_file_write(path)
    }
    fn create_dir_all<'a>(&'a self, path: &'a Path) -> Fut<'a, Result<(), IdeviceError>> {
        self.fs.create_dir_all(path)
    }
    fn remove<'a>(&'a self, path: &'a Path) -> Fut<'a, Result<(), IdeviceError>> {
        self.fs.remove(path)
    }
    fn rename<'a>(&'a self, from: &'a Path, to: &'a Path) -> Fut<'a, Result<(), IdeviceError>> {
        self.fs.rename(from, to)
    }
    fn copy<'a>(&'a self, src: &'a Path, dst: &'a Path) -> Fut<'a, Result<(), IdeviceError>> {
        self.fs.copy(src, dst)
    }
    fn exists<'a>(&'a self, path: &'a Path) -> Fut<'a, bool> {
        self.fs.exists(path)
    }
    fn is_dir<'a>(&'a self, path: &'a Path) -> Fut<'a, bool> {
        self.fs.is_dir(path)
    }
    fn list_dir<'a>(&'a self, path: &'a Path) -> Fut<'a, Result<Vec<DirEntryInfo>, IdeviceError>> {
        self.fs.list_dir(path)
    }
}

/// Checks the device's reply dictionary for an error code.
fn check_reply(reply: Option<plist::Dictionary>, what: &str) -> Result<()> {
    if let Some(r) = reply {
        let code = r
            .get("ErrorCode")
            .and_then(|v| v.as_unsigned_integer())
            .unwrap_or(0);
        if code != 0 {
            let desc = r
                .get("ErrorDescription")
                .and_then(|v| v.as_string())
                .unwrap_or("unknown error");
            bail!("{what} failed on the iPhone: error {code}: {desc}");
        }
    }
    Ok(())
}

/// Sets a backup password on the phone, which turns on encryption for every future backup.
/// The phone asks for its passcode to confirm, so it must be unlocked.
/// The password is passed straight to the phone and never stored.
pub async fn set_password(dev: &Device, password: &str) -> Result<()> {
    if device::will_encrypt(dev).await? {
        bail!("Backup encryption is already on for this iPhone.");
    }
    if password.chars().count() < MIN_PASSWORD_LEN {
        bail!("Please use at least {MIN_PASSWORD_LEN} characters.");
    }
    let scratch = std::env::temp_dir().join("ibackup-password");
    let mut mb = MobileBackup2Client::connect(&*dev.provider)
        .await
        .context("Opening the backup service failed")?;
    let result = mb
        .change_password_from_path(&scratch, None, Some(password), &FsBackupDelegate)
        .await;
    let _ = mb.disconnect().await;
    let _ = std::fs::remove_dir_all(&scratch);
    result.context("Setting the backup password failed")?;
    if !device::will_encrypt(dev).await? {
        bail!("The iPhone did not turn encryption on. Was the passcode entered on the phone?");
    }
    Ok(())
}

/// Tells the phone a sync is starting and takes the sync lock, as Apple's own tools do.
/// Best effort: if any step fails the backup still runs.
struct SyncLock {
    np: Option<NotificationProxyClient>,
    lock: Option<idevice::afc::file::OwnedFileDescriptor>,
}

const LOCK_FILE: &str = "/com.apple.itunes.lock_sync";

impl SyncLock {
    async fn take(dev: &Device) -> Self {
        let mut np = NotificationProxyClient::connect(&*dev.provider).await.ok();
        if let Some(np) = np.as_mut() {
            let _ = np
                .post_notification("com.apple.itunes-mobdev.syncWillStart")
                .await;
        }
        let mut lock = None;
        if let Ok(afc) = AfcClient::connect(&*dev.provider).await {
            if let Ok(mut fd) = afc.open_owned(LOCK_FILE, AfcFopenMode::Rw).await {
                if let Some(np) = np.as_mut() {
                    let _ = np
                        .post_notification("com.apple.itunes-mobdev.syncLockRequest")
                        .await;
                }
                if fd.lock(AfcLockOp::ExclusiveLock).await.is_ok() {
                    if let Some(np) = np.as_mut() {
                        let _ = np.post_notification("com.apple.itunes-mobdev.syncDidStart").await;
                    }
                }
                lock = Some(fd);
            }
        }
        Self { np, lock }
    }

    async fn release(mut self) {
        if let Some(mut fd) = self.lock.take() {
            let _ = fd.lock(AfcLockOp::Unlock).await;
            let _ = fd.close().await;
        }
        if let Some(np) = self.np.as_mut() {
            let _ = np
                .post_notification("com.apple.itunes-mobdev.syncDidFinish")
                .await;
        }
    }
}

/// Makes a full backup into `dir/<UDID>/` and returns that folder.
///
/// Refuses to run unencrypted unless `allow_unencrypted` is set, because an unencrypted
/// backup leaves out saved passwords, Health and Wi-Fi data.
pub async fn run(
    dev: &Device,
    dir: &Path,
    allow_unencrypted: bool,
    on_progress: &(dyn Fn(Progress) + Send + Sync),
) -> Result<PathBuf> {
    let encrypted = device::will_encrypt(dev).await?;
    if !encrypted && !allow_unencrypted {
        bail!(
            "Backup encryption is off. Set a backup password first. Encrypted backups also \
             include saved passwords, Health and Wi-Fi data."
        );
    }
    std::fs::create_dir_all(dir).with_context(|| format!("Cannot create {}", dir.display()))?;

    let lock = SyncLock::take(dev).await;
    let result = async {
        let mut mb = MobileBackup2Client::connect(&*dev.provider)
            .await
            .context("Opening the backup service failed")?;
        let mut opts = plist::Dictionary::new();
        opts.insert("ForceFullBackup".into(), plist::Value::Boolean(true));
        let delegate = Delegate {
            fs: FsBackupDelegate,
            on_progress,
        };
        let reply = mb.backup_from_path(dir, None, Some(opts), &delegate).await;
        let _ = mb.disconnect().await;
        check_reply(reply.context("Backup transfer failed")?, "Backup")
    }
    .await;
    lock.release().await;
    result?;

    let out = dir.join(&dev.udid);
    if !out.join("Manifest.db").exists() {
        bail!("The backup finished but Manifest.db is missing, so it is not complete.");
    }
    Ok(out)
}
