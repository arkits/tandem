//! Persistent state: paired devices and their pinned certificates.

use std::collections::BTreeMap;
use std::path::PathBuf;

use base64::Engine;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TrustedDevice {
    pub name: String,
    pub device_type: String,
    pub protocol_version: i64,
    /// Base64 DER of the pinned certificate.
    pub certificate: String,
    #[serde(default)]
    pub last_address: Option<String>,
}

impl TrustedDevice {
    pub fn cert_der(&self) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(&self.certificate)
            .unwrap_or_default()
    }
    pub fn encode_cert(der: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(der)
    }
}

#[derive(Debug)]
pub struct TrustStore {
    path: Option<PathBuf>,
    pub devices: BTreeMap<String, TrustedDevice>,
}

impl TrustStore {
    pub fn load(path: Option<PathBuf>) -> Self {
        let devices = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        TrustStore { path, devices }
    }

    pub fn save(&self) {
        let Some(path) = &self.path else { return };
        match serde_json::to_vec_pretty(&self.devices) {
            Ok(bytes) => {
                if let Err(e) = std::fs::write(path, bytes) {
                    tracing::warn!("saving trusted devices: {e}");
                }
            }
            Err(e) => tracing::warn!("serializing trusted devices: {e}"),
        }
    }
}
