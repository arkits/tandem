//! SQLite cache of messages and contacts, so the app starts with full history
//! instead of re-syncing from the phone.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use base64::Engine;
use parking_lot::Mutex;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

use crate::model::{Attachment, Contact, SmsMessage};

pub struct Db {
    conn: Mutex<Connection>,
}

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
CREATE TABLE IF NOT EXISTS messages (
    device TEXT NOT NULL,
    thread_id INTEGER NOT NULL,
    date INTEGER NOT NULL,
    uid INTEGER NOT NULL,
    body TEXT NOT NULL,
    addresses TEXT NOT NULL,
    kind INTEGER NOT NULL,
    read INTEGER NOT NULL,
    event INTEGER NOT NULL,
    sub_id INTEGER NOT NULL,
    attachments TEXT NOT NULL,
    PRIMARY KEY (device, thread_id, date, uid)
);
CREATE TABLE IF NOT EXISTS contacts (
    device TEXT NOT NULL,
    uid TEXT NOT NULL,
    ts INTEGER NOT NULL,
    name TEXT NOT NULL,
    phones TEXT NOT NULL,
    photo BLOB,
    PRIMARY KEY (device, uid)
);
";

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

impl Db {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch(SCHEMA)?;
        Ok(Db {
            conn: Mutex::new(conn),
        })
    }

    pub fn in_memory() -> anyhow::Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        Ok(Db {
            conn: Mutex::new(conn),
        })
    }

    pub fn save_messages(&self, device: &str, msgs: &[SmsMessage]) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO messages
                 (device, thread_id, date, uid, body, addresses, kind, read, event, sub_id, attachments)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            for m in msgs {
                let atts: Vec<Value> = m
                    .attachments
                    .iter()
                    .map(|a| {
                        json!({
                            "part_id": a.part_id,
                            "mime_type": a.mime_type,
                            "unique_identifier": a.unique_identifier,
                            "thumbnail": a.thumbnail.as_ref().map(|t| b64().encode(t.as_slice())),
                        })
                    })
                    .collect();
                stmt.execute(params![
                    device,
                    m.thread_id,
                    m.date,
                    m.uid,
                    m.body,
                    serde_json::to_string(&m.addresses)?,
                    m.kind,
                    m.read,
                    m.event,
                    m.sub_id,
                    serde_json::to_string(&atts)?,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Save messages, first dropping earlier copies with the same uid (whose date may differ).
    pub fn replace_messages(&self, device: &str, msgs: &[SmsMessage]) -> anyhow::Result<()> {
        {
            let mut conn = self.conn.lock();
            let tx = conn.transaction()?;
            {
                let mut stmt = tx.prepare_cached(
                    "DELETE FROM messages WHERE device = ?1 AND thread_id = ?2 AND uid = ?3",
                )?;
                for m in msgs {
                    stmt.execute(params![device, m.thread_id, m.uid])?;
                }
            }
            tx.commit()?;
        }
        self.save_messages(device, msgs)
    }

    pub fn load_messages(&self, device: &str) -> anyhow::Result<Vec<SmsMessage>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT thread_id, date, uid, body, addresses, kind, read, event, sub_id, attachments
             FROM messages WHERE device = ?1",
        )?;
        let rows = stmt.query_map(params![device], |r| {
            let addresses: String = r.get(4)?;
            let atts: String = r.get(9)?;
            Ok(SmsMessage {
                thread_id: r.get(0)?,
                date: r.get(1)?,
                uid: r.get(2)?,
                body: r.get(3)?,
                addresses: serde_json::from_str(&addresses).unwrap_or_default(),
                kind: r.get(5)?,
                read: r.get(6)?,
                event: r.get(7)?,
                sub_id: r.get(8)?,
                attachments: parse_attachments(&atts),
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn save_contacts(&self, device: &str, contacts: &[(Contact, i64)]) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO contacts (device, uid, ts, name, phones, photo)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for (c, ts) in contacts {
                stmt.execute(params![
                    device,
                    c.uid,
                    ts,
                    c.name,
                    serde_json::to_string(&c.phones)?,
                    c.photo.as_ref().map(|p| p.as_slice()),
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_contacts(&self, device: &str, uids: &[String]) -> anyhow::Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        for u in uids {
            tx.execute(
                "DELETE FROM contacts WHERE device = ?1 AND uid = ?2",
                params![device, u],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Contacts with the phone-side timestamp they were stored at.
    pub fn load_contacts(&self, device: &str) -> anyhow::Result<Vec<(Contact, i64)>> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT uid, ts, name, phones, photo FROM contacts WHERE device = ?1")?;
        let rows = stmt.query_map(params![device], |r| {
            let phones: String = r.get(3)?;
            let photo: Option<Vec<u8>> = r.get(4)?;
            Ok((
                Contact {
                    uid: r.get(0)?,
                    name: r.get(2)?,
                    phones: serde_json::from_str(&phones).unwrap_or_default(),
                    photo: photo.map(Arc::new),
                },
                r.get::<_, i64>(1)?,
            ))
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn contact_timestamps(&self, device: &str) -> HashMap<String, i64> {
        self.load_contacts(device)
            .map(|v| v.into_iter().map(|(c, ts)| (c.uid, ts)).collect())
            .unwrap_or_default()
    }

    pub fn forget_device(&self, device: &str) -> anyhow::Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM messages WHERE device = ?1", params![device])?;
        conn.execute("DELETE FROM contacts WHERE device = ?1", params![device])?;
        Ok(())
    }
}

fn parse_attachments(s: &str) -> Vec<Attachment> {
    let v: Vec<Value> = serde_json::from_str(s).unwrap_or_default();
    v.iter()
        .filter_map(|a| {
            Some(Attachment {
                part_id: a.get("part_id")?.as_i64()?,
                mime_type: a
                    .get("mime_type")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .into(),
                unique_identifier: a
                    .get("unique_identifier")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .into(),
                thumbnail: a
                    .get("thumbnail")
                    .and_then(Value::as_str)
                    .and_then(|t| b64().decode(t).ok())
                    .map(Arc::new),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let db = Db::in_memory().unwrap();
        let m = SmsMessage {
            uid: 1,
            thread_id: 7,
            date: 100,
            body: "hi".into(),
            addresses: vec!["+1555".into()],
            kind: 1,
            read: false,
            event: 1,
            sub_id: 2,
            attachments: vec![Attachment {
                part_id: 3,
                mime_type: "image/jpeg".into(),
                unique_identifier: "x".into(),
                thumbnail: Some(Arc::new(vec![1, 2, 3])),
            }],
        };
        db.save_messages("d", &[m.clone(), m.clone()]).unwrap();
        assert_eq!(db.load_messages("d").unwrap(), vec![m]);
        let c = Contact {
            uid: "u".into(),
            name: "N".into(),
            phones: vec!["1".into()],
            photo: None,
        };
        db.save_contacts("d", &[(c.clone(), 5)]).unwrap();
        assert_eq!(db.load_contacts("d").unwrap(), vec![(c, 5)]);
        assert_eq!(db.contact_timestamps("d")["u"], 5);
        db.forget_device("d").unwrap();
        assert!(db.load_messages("d").unwrap().is_empty());
    }
}
