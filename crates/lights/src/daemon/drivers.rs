//! One run of each driver, for [`crate::supervise`] to restart: the hub's
//! observation loop, the WiZ driver and the Tuya driver.

use std::io;
use std::path::Path;
use std::sync::Arc;

use lights_core::home::Lan;
use lights_core::hub::Hub;
use lights_domain::DriverEnd;
use lights_wiz::WizBulb;

use crate::neighbours::Watched;
use crate::paths::Paths;
use crate::secrets::Secrets;
use crate::wiring::{self, TuyaLight, TuyaRun};

/// What the driver runs need.
pub struct Drivers<'a> {
    /// The state directory (for `secrets.json`).
    pub paths: &'a Paths,
    /// The home LAN.
    pub lan: Lan,
    /// WiZ bulbs and their original driver ends.
    pub wiz: &'a [(WizBulb, DriverEnd)],
    /// Tuya lights.
    pub tuya: &'a [TuyaLight],
    /// Every light, for repairing this Mac's hardware-address entries.
    pub neighbours: &'a [Watched],
}

/// Follow every driver's observations until the hub stops.
pub async fn hub(hub: Arc<Hub>) -> io::Result<()> {
    hub.run().await;
    Ok(())
}

/// One WiZ driver run.
pub async fn wiz(drivers: &Drivers<'_>) -> io::Result<()> {
    let bulbs = drivers.wiz;
    let result = lights_wiz::run(drivers.lan, wiring::wiz_run(bulbs)).await;
    driver_down("WiZ", bulbs.iter().map(|(_, end)| end), &result);
    result
}

/// One Tuya driver run. Secrets are read when a run starts. A run with at
/// least one keyed bulb lasts until a socket error, so a key added while it
/// runs takes `lights restart`; with no keyed bulb the run ends at once and
/// retries, so the first key is picked up without one.
pub async fn tuya(drivers: &Drivers<'_>) -> io::Result<()> {
    let lights = drivers.tuya;
    let result = match tuya_bulbs(&drivers.paths.secrets(), lights) {
        Ok(bulbs) => lights_tuya::run(drivers.lan, bulbs).await,
        Err(e) => Err(e),
    };
    driver_down("Tuya", lights.iter().map(|light| &light.end), &result);
    result
}

fn tuya_bulbs(secrets: &Path, lights: &[TuyaLight]) -> io::Result<TuyaRun> {
    let secrets = Secrets::load(secrets).map_err(|e| {
        let why = format!("cannot read {}: {e}", secrets.display());
        io::Error::new(e.kind(), why)
    })?;
    wiring::tuya_run(lights, &secrets).map_err(io::Error::other)
}

/// Once a driver run ends its bulbs are not being driven: say so in their
/// observations, so HomeKit shows "No Response" and doctor says why.
fn driver_down<'a>(
    driver: &str,
    ends: impl Iterator<Item = &'a DriverEnd>,
    result: &io::Result<()>,
) {
    let why = match result {
        Ok(()) => format!("{driver} driver stopped; restarting"),
        Err(e) => format!("{driver} driver: {e}; retrying"),
    };
    for end in ends {
        wiring::mark_offline(end, &why);
    }
}
