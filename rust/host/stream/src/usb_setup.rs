//! Set up: the one step, in the console or in Nightjar, after which this PC takes USB devices
//! from its owner's devices. It installs the USB/IP driver Rubylight ships, unless the PC has it
//! already, and turns `usb_forwarding` on.

use crate::{power_action::idle_or_busy, state::Shared};
use butterpollo_session::{power_action::Busy, state::Client};
pub use rubylight_native_api::usb::UsbHostState;
use std::{
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// How often paired devices may start it within [`STARTS_WITHIN`].
const STARTS: usize = 3;
const STARTS_WITHIN: Duration = Duration::from_secs(600);

/// What the running or the last installation came to; forgotten when the host restarts.
#[derive(Default)]
pub struct UsbSetup(Mutex<Progress>);
#[derive(Default)]
struct Progress {
    running: bool,
    /// The driver works after Windows restarts.
    restart: bool,
    error: Option<String>,
    /// When paired devices started it lately.
    starts: Vec<Instant>,
}
impl UsbSetup {
    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// Why the last installation failed.
    pub fn error(&self) -> Option<String> {
        self.progress().error.clone()
    }
}

/// Why Set up did not start.
#[derive(Debug)]
pub enum Refusal {
    /// The owner turned USB devices off in the console; only the console turns them on again.
    Off,
    /// This PC's administrator has to install the driver (Linux).
    Administrator,
    Busy(Busy),
    TooOften,
    Failed(anyhow::Error),
}

/// Whether this kind of PC takes USB devices at all.
pub fn supported() -> bool {
    cfg!(not(target_os = "macos"))
}

/// Where this PC stands.
pub fn state(h: &Shared) -> UsbHostState {
    let (on, turned_off) = {
        let config = h.config.read().unwrap_or_else(PoisonError::into_inner);
        let on = config.usb_forwarding();
        (on, !on && config.values.contains_key("usb_forwarding"))
    };
    let (running, restart) = {
        let progress = h.usb_setup.progress();
        (progress.running, progress.restart)
    };
    match h.usb.ready() {
        _ if running => UsbHostState::SettingUp,
        _ if turned_off => UsbHostState::Off,
        _ if on && restart => UsbHostState::NeedsRestart,
        true if on => UsbHostState::Ready,
        false if !h.usb.installable() => UsbHostState::NeedsAdministrator,
        _ => UsbHostState::NeedsSetup,
    }
}

/// What `client` is told: a guest, or a device that may not use USB, learns nothing of the PC.
pub fn state_for(h: &Shared, client: &Client, guest: bool) -> UsbHostState {
    if !client.allows_usb() {
        return UsbHostState::NotAllowed;
    }
    match state(h) {
        UsbHostState::Ready => UsbHostState::Ready,
        _ if guest => UsbHostState::NotAllowed,
        state => state,
    }
}

/// Starts Set up, for a paired device (`from_device`) or the console. `turn_on` saves
/// `usb_forwarding`. Done at once where the driver is there; else the installation goes on
/// in the background and [`state`] tells how it stands.
pub fn start(
    h: &Shared,
    from_device: bool,
    turn_on: impl FnOnce(&Shared) -> anyhow::Result<()> + Send + 'static,
) -> Result<(), Refusal> {
    match state(h) {
        UsbHostState::Ready | UsbHostState::SettingUp | UsbHostState::NeedsRestart => return Ok(()),
        UsbHostState::Off if from_device => return Err(Refusal::Off),
        UsbHostState::NeedsAdministrator => return Err(Refusal::Administrator),
        _ => {}
    }
    let installed = h.usb.ready();
    if !installed && !h.usb.installable() {
        return Err(Refusal::Administrator);
    }
    // Turning it on from the console disturbs no stream; the driver's installation restarts USB
    // hubs, and no device changes this PC under somebody else's game.
    if from_device || !installed {
        drop(idle_or_busy(h).map_err(Refusal::Busy)?);
    }
    {
        let mut progress = h.usb_setup.progress();
        if progress.running {
            return Ok(());
        }
        if from_device {
            let now = Instant::now();
            progress
                .starts
                .retain(|at| now.saturating_duration_since(*at) < STARTS_WITHIN);
            if progress.starts.len() >= STARTS {
                return Err(Refusal::TooOften);
            }
            progress.starts.push(now);
        }
        progress.error = None;
        progress.running = !installed;
    }
    if installed {
        return turn_on(h).map_err(Refusal::Failed);
    }
    let host = h.clone();
    let spawned = std::thread::Builder::new()
        .name("usb-setup".into())
        .spawn(move || {
            let running = Running(&host);
            tracing::info!("USB setup: installing the USB/IP driver");
            let result = host.usb.install(&host).and_then(|restart| {
                turn_on(&host)?;
                Ok(restart)
            });
            running.finish(result);
        });
    if let Err(error) = spawned {
        h.usb_setup.progress().running = false;
        return Err(Refusal::Failed(error.into()));
    }
    Ok(())
}

/// An installation under way: it ends as failed unless it says how it went.
struct Running<'a>(&'a Shared);
impl Running<'_> {
    fn finish(self, result: anyhow::Result<bool>) {
        let mut progress = self.0.usb_setup.progress();
        progress.running = false;
        match result {
            Ok(restart) => {
                tracing::info!(restart, "USB setup: done");
                progress.restart = restart;
            }
            Err(error) => {
                let error = format!("{error:#}");
                tracing::error!(%error, "USB setup failed");
                progress.error = Some(error);
            }
        }
    }
}
impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut progress = self.0.usb_setup.progress();
        if std::mem::take(&mut progress.running) {
            progress.error = Some("The installation stopped unexpectedly. Try again.".into());
        }
    }
}

#[cfg(test)]
mod tests;
