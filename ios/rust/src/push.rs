//! Has a host tell this device, through a relay, when a session waits (`swarmd push`).

use std::time::Duration;

use crate::{ssh, Connection, SwarmError};

/// What a host needs to reach this device.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct PushDevice {
    /// The device's name for itself.
    pub id: String,
    pub relay: String,
    pub ticket: String,
    /// What the device calls this host.
    pub host: String,
    /// When a program waits for the user. Without this there's only the Live Activity.
    pub waits: bool,
    /// Also when one is done or has failed.
    pub done: bool,
    /// The ticket of a Live Activity for this host.
    pub activity: Option<String>,
}

#[uniffi::export(async_runtime = "tokio")]
impl Connection {
    /// Registers the device, or changes how it's registered.
    pub async fn push_add(&self, device: PushDevice) -> Result<(), SwarmError> {
        let json = serde_json::json!({
            "id": device.id, "relay": device.relay, "ticket": device.ticket, "host": device.host, "waits": device.waits,
            "done": device.done, "activity": device.activity,
        });
        self.push(&["add"], Some(json.to_string().into_bytes())).await
    }

    pub async fn push_remove(&self, device: String) -> Result<(), SwarmError> {
        self.push(&["rm", "--", &device], None).await
    }

    /// Has the host send the device a notification now.
    pub async fn push_test(&self, device: String) -> Result<(), SwarmError> {
        self.push(&["test", "--", &device], None).await
    }
}

impl Connection {
    async fn push(&self, args: &[&str], input: Option<Vec<u8>>) -> Result<(), SwarmError> {
        let args = [&["push"], args].concat();
        match self.link.run(ssh::FIND_SWARMD, &args, input, 4096, Duration::from_secs(40)).await {
            Ok(_) => Ok(()),
            Err(e) if e.to_string().contains("unrecognized subcommand") => {
                Err(SwarmError::Failed { reason: "swarmd on this host is too old to send notifications. Update it.".into() })
            }
            Err(e) => Err(e.into()),
        }
    }
}
