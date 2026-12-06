//! Wire format: one JSON object per line.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const PROTOCOL_VERSION: i64 = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Packet {
    #[serde(default)]
    pub id: Value,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub body: Map<String, Value>,
    #[serde(
        rename = "payloadSize",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub payload_size: Option<i64>,
    #[serde(
        rename = "payloadTransferInfo",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub payload_transfer_info: Option<Map<String, Value>>,
}

impl Packet {
    pub fn new(kind: impl Into<String>, body: Value) -> Self {
        let body = match body {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        Packet {
            id: Value::from(now_ms()),
            kind: kind.into(),
            body,
            payload_size: None,
            payload_transfer_info: None,
        }
    }

    pub fn to_line(&self) -> Vec<u8> {
        let mut v = serde_json::to_vec(self).expect("packet serializes");
        v.push(b'\n');
        v
    }

    pub fn parse(line: &[u8]) -> anyhow::Result<Self> {
        let p: Packet = serde_json::from_slice(line)?;
        if p.kind.is_empty() {
            anyhow::bail!("packet without type");
        }
        Ok(p)
    }

    pub fn str(&self, key: &str) -> Option<&str> {
        self.body.get(key).and_then(Value::as_str)
    }

    pub fn string(&self, key: &str) -> Option<String> {
        self.body.get(key).and_then(value_to_string)
    }

    pub fn int(&self, key: &str) -> Option<i64> {
        self.body.get(key).and_then(value_to_i64)
    }

    pub fn bool(&self, key: &str) -> Option<bool> {
        self.body.get(key).and_then(value_to_bool)
    }

    pub fn string_list(&self, key: &str) -> Vec<String> {
        self.body
            .get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(value_to_string).collect())
            .unwrap_or_default()
    }

    pub fn payload_port(&self) -> Option<u16> {
        self.payload_transfer_info
            .as_ref()?
            .get("port")
            .and_then(value_to_i64)
            .and_then(|p| u16::try_from(p).ok())
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn now_secs() -> i64 {
    now_ms() / 1000
}

/// Android sometimes sends numbers as strings ("date": "1518846484880").
pub fn value_to_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(*b as i64),
        _ => None,
    }
}

pub fn value_to_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_i64().map(|i| i != 0),
        Value::String(s) => match s.as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

pub fn value_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn roundtrip_and_lenient_fields() {
        let line = br#"{"id":"12","type":"kdeconnect.sms.messages","body":{"date":"1518846484880","read":1}}"#;
        let p = Packet::parse(line).unwrap();
        assert_eq!(p.kind, "kdeconnect.sms.messages");
        assert_eq!(p.int("date"), Some(1518846484880));
        assert_eq!(p.bool("read"), Some(true));

        let out = Packet::new("kdeconnect.ping", json!({"message": "hi"})).to_line();
        assert_eq!(*out.last().unwrap(), b'\n');
        let back = Packet::parse(&out[..out.len() - 1]).unwrap();
        assert_eq!(back.str("message"), Some("hi"));
        assert!(back.payload_size.is_none());
    }

    #[test]
    fn payload_port() {
        let p = Packet::parse(
            br#"{"id":1,"type":"kdeconnect.notification","body":{},"payloadSize":10,"payloadTransferInfo":{"port":1739}}"#,
        )
        .unwrap();
        assert_eq!(p.payload_port(), Some(1739));
        assert_eq!(p.payload_size, Some(10));
    }
}
