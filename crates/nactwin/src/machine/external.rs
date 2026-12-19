//! A "launcher" for an emulator that is already running: it only reports the endpoints.

use std::sync::Arc;

use nac_link::{Stop, Traffic};

use super::{Endpoints, Launcher, Machine, MachineError, MachineState};
use crate::firmware::BootImage;
use crate::settings::EffectiveSettings;

/// Attaches to an emulator started outside the app at known endpoints.
#[derive(Clone, Debug)]
pub struct ExternalLauncher {
    endpoints: Endpoints,
}

impl ExternalLauncher {
    pub fn new(endpoints: Endpoints) -> Self {
        ExternalLauncher { endpoints }
    }
}

impl Launcher for ExternalLauncher {
    /// The machine runs elsewhere: nothing here connects to its VUC but the app's controls.
    fn launch(
        &self,
        image: &BootImage,
        _settings: &EffectiveSettings,
        _vuc_traffic: Arc<Traffic>,
        _cancel: &Stop,
    ) -> Result<Box<dyn Machine>, MachineError> {
        log::info!(
            "attaching to the emulator at {} (boot image {} is not started by this launcher)",
            self.endpoints.vnc,
            image.rootfs.display()
        );
        Ok(Box::new(ExternalMachine { endpoints: self.endpoints.clone(), stopped: false }))
    }
}

struct ExternalMachine {
    endpoints: Endpoints,
    stopped: bool,
}

impl Machine for ExternalMachine {
    fn endpoints(&self) -> &Endpoints {
        &self.endpoints
    }

    /// What an emulator started elsewhere has installed isn't this app's to record.
    fn install_complete(&mut self) -> bool {
        false
    }

    fn state(&mut self) -> MachineState {
        if self.stopped {
            MachineState::Exited { reason: "detached".into() }
        } else {
            MachineState::Running
        }
    }

    fn stop(&mut self) {
        // Not ours to stop: just detach.
        self.stopped = true;
    }
}
