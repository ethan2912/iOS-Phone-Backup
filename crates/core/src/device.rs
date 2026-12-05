//! Finding the iPhone through Apple's USB service and reading basic facts about it.

use anyhow::{bail, Context, Result};
use idevice::{
    lockdown::LockdownClient,
    provider::IdeviceProvider,
    usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdConnection, UsbmuxdDevice},
    IdeviceService,
};

const LABEL: &str = "ibackup";

/// A connected iPhone that jobs can run against.
pub struct Device {
    pub udid: String,
    pub(crate) provider: Box<dyn IdeviceProvider>,
}

/// What a front end shows in a device list.
#[derive(Clone, Debug)]
pub struct DeviceSummary {
    pub udid: String,
    pub name: Option<String>,
    pub model: Option<String>,
    pub ios_version: Option<String>,
    pub backup_encrypted: bool,
    /// Set when the phone is plugged in but cannot be used yet (e.g. not trusted).
    pub problem: Option<String>,
}

impl DeviceSummary {
    /// A one-line label such as `My iPhone (iPhone15,4, iOS 26.1)`.
    pub fn label(&self) -> String {
        let name = self.name.as_deref().unwrap_or("iPhone");
        match (&self.model, &self.ios_version) {
            (Some(m), Some(v)) => format!("{name} ({m}, iOS {v})"),
            _ => name.to_string(),
        }
    }
}

async fn usb_devices() -> Result<Vec<UsbmuxdDevice>> {
    let mut mux = UsbmuxdConnection::default().await.context(
        "Could not reach Apple's USB service. Install the Apple Devices app from the \
         Microsoft Store, open it once, and plug the iPhone in.",
    )?;
    let devices = mux.get_devices().await.context("Listing devices failed")?;
    Ok(devices
        .into_iter()
        .filter(|d| matches!(d.connection_type, Connection::Usb))
        .collect())
}

fn to_device(d: UsbmuxdDevice) -> Device {
    let provider: Box<dyn IdeviceProvider> = Box::new(d.to_provider(UsbmuxdAddr::default(), LABEL));
    Device {
        udid: d.udid,
        provider,
    }
}

/// Picks the connected iPhone, or the one with the given UDID.
pub async fn pick(udid: Option<&str>) -> Result<Device> {
    let devices = usb_devices().await?;
    let dev = match udid {
        Some(u) => devices.into_iter().find(|d| d.udid == u),
        None => {
            if devices.len() > 1 {
                bail!("More than one iPhone is connected. Choose one by its UDID.");
            }
            devices.into_iter().next()
        }
    };
    let Some(dev) = dev else {
        bail!("No iPhone found over USB. Plug it in, unlock it, and tap Trust if asked.");
    };
    Ok(to_device(dev))
}

/// Opens a paired lockdown session. Fails with a clear message if the PC is not trusted yet.
pub(crate) async fn lockdown(dev: &Device) -> Result<LockdownClient> {
    let pairing = dev.provider.get_pairing_file().await.context(
        "This PC is not paired with the iPhone yet. Unlock the phone, open the Apple Devices \
         app, and tap Trust on the phone when it asks.",
    )?;
    let mut ld = LockdownClient::connect(&*dev.provider).await?;
    ld.start_session(&pairing)
        .await
        .context("Starting a session with the iPhone failed")?;
    Ok(ld)
}

async fn string_value(ld: &mut LockdownClient, key: &str) -> Option<String> {
    let v = ld.get_value(Some(key), None).await.ok()?;
    v.as_string().map(str::to_string)
}

async fn encrypted(ld: &mut LockdownClient) -> bool {
    ld.get_value(Some("WillEncrypt"), Some("com.apple.mobile.backup"))
        .await
        .ok()
        .and_then(|v| v.as_boolean())
        .unwrap_or(false)
}

/// Whether the phone will encrypt the backups it sends.
pub async fn will_encrypt(dev: &Device) -> Result<bool> {
    let mut ld = lockdown(dev).await?;
    Ok(encrypted(&mut ld).await)
}

/// Lists every iPhone connected over USB, with name, model, iOS version and encryption state.
pub async fn list() -> Result<Vec<DeviceSummary>> {
    let mut out = Vec::new();
    for d in usb_devices().await? {
        let dev = to_device(d);
        let mut s = DeviceSummary {
            udid: dev.udid.clone(),
            name: None,
            model: None,
            ios_version: None,
            backup_encrypted: false,
            problem: None,
        };
        match lockdown(&dev).await {
            Ok(mut ld) => {
                s.name = string_value(&mut ld, "DeviceName").await;
                s.model = string_value(&mut ld, "ProductType").await;
                s.ios_version = string_value(&mut ld, "ProductVersion").await;
                s.backup_encrypted = encrypted(&mut ld).await;
            }
            Err(e) => s.problem = Some(format!("{e:#}")),
        }
        out.push(s);
    }
    Ok(out)
}
