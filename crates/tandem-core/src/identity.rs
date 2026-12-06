//! Our own device identity: device id, name, type and the self-signed certificate.

use std::path::Path;

use anyhow::Context;
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_ECDSA_P256_SHA256};

#[derive(Clone)]
pub struct Identity {
    pub device_id: String,
    pub name: String,
    pub device_type: String,
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("device_id", &self.device_id)
            .field("name", &self.name)
            .field("device_type", &self.device_type)
            .finish()
    }
}

pub fn new_device_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub fn is_valid_device_id(id: &str) -> bool {
    (32..=38).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Mirrors kdeconnect's `DeviceInfo::filterName`.
pub fn filter_name(input: &str) -> String {
    input
        .chars()
        .filter(|c| !"\"',;:.!?()[]<>".contains(*c))
        .take(32)
        .collect()
}

pub fn generate_cert(device_id: &str) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    let mut params = CertificateParams::new(Vec::<String>::new())?;
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, device_id);
    dn.push(DnType::OrganizationName, "KDE");
    dn.push(DnType::OrganizationalUnitName, "Kde connect");
    params.distinguished_name = dn;
    let now = time_now();
    params.not_before = now - rcgen_duration_days(365);
    params.not_after = now + rcgen_duration_days(3650);
    params.serial_number = Some(rcgen::SerialNumber::from(vec![1u8]));
    let cert = params.self_signed(&key)?;
    Ok((cert.der().to_vec(), key.serialize_der()))
}

fn time_now() -> time::OffsetDateTime {
    time::OffsetDateTime::now_utc()
}

fn rcgen_duration_days(days: i64) -> time::Duration {
    time::Duration::days(days)
}

impl Identity {
    /// Load the identity from `dir`, creating it on first run.
    pub fn load_or_create(dir: &Path, name: &str, device_type: &str) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        let id_path = dir.join("device_id");
        let cert_path = dir.join("certificate.der");
        let key_path = dir.join("private_key.der");

        let device_id = match std::fs::read_to_string(&id_path) {
            Ok(s) if is_valid_device_id(s.trim()) => s.trim().to_string(),
            _ => {
                let id = new_device_id();
                std::fs::write(&id_path, &id)?;
                let _ = std::fs::remove_file(&cert_path);
                id
            }
        };

        let (cert_der, key_der) = match (std::fs::read(&cert_path), std::fs::read(&key_path)) {
            (Ok(c), Ok(k)) => (c, k),
            _ => {
                let (c, k) = generate_cert(&device_id)?;
                std::fs::write(&cert_path, &c)?;
                write_private(&key_path, &k)?;
                (c, k)
            }
        };

        Ok(Identity {
            device_id,
            name: filter_name(name),
            device_type: device_type.to_string(),
            cert_der,
            key_der,
        })
    }

    /// An ephemeral identity, used by tests and the fake peer.
    pub fn ephemeral(name: &str, device_type: &str) -> anyhow::Result<Self> {
        let device_id = new_device_id();
        let (cert_der, key_der) = generate_cert(&device_id)?;
        Ok(Identity {
            device_id,
            name: filter_name(name),
            device_type: device_type.into(),
            cert_der,
            key_der,
        })
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// A sensible default display name and type for this machine.
pub fn default_name_and_type() -> (String, String) {
    let name = hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .map(|h| h.trim_end_matches(".local").to_string())
        .unwrap_or_else(|| "Tandem".into());
    let kind = if cfg!(target_os = "macos") {
        let batt = std::process::Command::new("pmset")
            .args(["-g", "batt"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        if batt.contains("InternalBattery") {
            "laptop"
        } else {
            "desktop"
        }
    } else {
        "desktop"
    };
    (filter_name(&name), kind.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_names() {
        let id = new_device_id();
        assert_eq!(id.len(), 32);
        assert!(is_valid_device_id(&id));
        assert!(!is_valid_device_id("short"));
        assert_eq!(filter_name("Archit's Mac (Pro)!"), "Archits Mac Pro");
    }

    #[test]
    fn cert_has_device_id_cn() {
        let id = new_device_id();
        let (der, _) = generate_cert(&id).unwrap();
        assert_eq!(crate::tls::cert_common_name(&der).unwrap(), id);
    }

    #[test]
    fn persists() {
        let dir = tempfile::tempdir().unwrap();
        let a = Identity::load_or_create(dir.path(), "A", "laptop").unwrap();
        let b = Identity::load_or_create(dir.path(), "A", "laptop").unwrap();
        assert_eq!(a.device_id, b.device_id);
        assert_eq!(a.cert_der, b.cert_der);
    }
}
