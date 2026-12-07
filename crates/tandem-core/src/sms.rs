//! In-memory message store for one device.

use std::collections::{BTreeMap, HashMap};

use crate::contacts::phone_key;
use crate::model::{Contact, Conversation, SmsMessage};

#[derive(Debug, Default)]
pub struct MessageStore {
    /// thread id -> (date, uid) -> message
    threads: HashMap<i64, BTreeMap<(i64, i64), SmsMessage>>,
}

impl MessageStore {
    /// Insert messages. Returns the thread ids that changed.
    pub fn insert(&mut self, msgs: impl IntoIterator<Item = SmsMessage>) -> Vec<i64> {
        let mut changed = Vec::new();
        for m in msgs {
            let t = self.threads.entry(m.thread_id).or_default();
            let key = (m.date, m.uid);
            if t.get(&key) != Some(&m) {
                if !changed.contains(&m.thread_id) {
                    changed.push(m.thread_id);
                }
                t.insert(key, m);
            }
        }
        changed
    }

    /// Insert messages whose timestamp may change between updates (Google Messages
    /// sends a message again when its status changes). Replaces by uid.
    pub fn upsert(&mut self, msgs: impl IntoIterator<Item = SmsMessage>) -> Vec<i64> {
        let mut changed = Vec::new();
        for m in msgs {
            let t = self.threads.entry(m.thread_id).or_default();
            let stale: Vec<(i64, i64)> = t
                .keys()
                .filter(|k| k.1 == m.uid && k.0 != m.date)
                .copied()
                .collect();
            let key = (m.date, m.uid);
            if !stale.is_empty() || t.get(&key) != Some(&m) {
                for k in stale {
                    t.remove(&k);
                }
                if !changed.contains(&m.thread_id) {
                    changed.push(m.thread_id);
                }
                t.insert(key, m);
            }
        }
        changed
    }

    pub fn latest(&self, thread_id: i64) -> Option<&SmsMessage> {
        self.threads.get(&thread_id)?.values().next_back()
    }

    pub fn clear(&mut self) {
        self.threads.clear();
    }

    pub fn thread(&self, thread_id: i64) -> Vec<SmsMessage> {
        self.threads
            .get(&thread_id)
            .map(|t| t.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn oldest_date(&self, thread_id: i64) -> Option<i64> {
        self.threads.get(&thread_id)?.keys().next().map(|k| k.0)
    }

    /// Whether the user has sent anything in the thread.
    pub fn has_outgoing(&self, thread_id: i64) -> bool {
        self.threads
            .get(&thread_id)
            .is_some_and(|t| t.values().any(|m| m.is_outgoing()))
    }

    /// The newest message the user received in the thread.
    pub fn last_incoming(&self, thread_id: i64) -> Option<&SmsMessage> {
        self.threads
            .get(&thread_id)?
            .values()
            .rev()
            .find(|m| !m.is_outgoing())
    }

    pub fn thread_len(&self, thread_id: i64) -> usize {
        self.threads.get(&thread_id).map_or(0, |t| t.len())
    }

    pub fn is_empty(&self) -> bool {
        self.threads.is_empty()
    }

    /// Conversations, newest first.
    pub fn conversations(&self, contacts: &ContactBook) -> Vec<Conversation> {
        let mut out: Vec<Conversation> = self
            .threads
            .iter()
            .filter_map(|(&thread_id, msgs)| {
                let latest = msgs.values().next_back()?.clone();
                // Addresses can differ between messages in a group; take the union.
                let mut addresses: Vec<String> = Vec::new();
                let mut seen = Vec::new();
                for m in msgs.values().rev().take(50) {
                    for a in &m.addresses {
                        let k = phone_key(a);
                        if !seen.contains(&k) {
                            seen.push(k);
                            addresses.push(a.clone());
                        }
                    }
                }
                let names: Vec<String> =
                    addresses.iter().map(|a| contacts.display_name(a)).collect();
                let avatar = if addresses.len() == 1 {
                    contacts.lookup(&addresses[0]).and_then(|c| c.photo.clone())
                } else {
                    None
                };
                let known = addresses.iter().any(|a| contacts.lookup(a).is_some());
                let spam = crate::spam::is_spam(
                    &addresses,
                    known,
                    self.has_outgoing(thread_id),
                    self.last_incoming(thread_id).map_or("", |m| &m.body),
                );
                Some(Conversation {
                    thread_id,
                    display_name: if names.is_empty() {
                        "Unknown".into()
                    } else {
                        names.join(", ")
                    },
                    addresses,
                    unread: !latest.read && !latest.is_outgoing(),
                    latest,
                    avatar,
                    rcs: false,
                    spam,
                })
            })
            .collect();
        out.sort_by_key(|c| std::cmp::Reverse(c.latest.date));
        out
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<SmsMessage> {
        let q = query.to_lowercase();
        let mut hits: Vec<SmsMessage> = self
            .threads
            .values()
            .flat_map(|t| t.values())
            .filter(|m| m.body.to_lowercase().contains(&q))
            .cloned()
            .collect();
        hits.sort_by_key(|m| std::cmp::Reverse(m.date));
        hits.truncate(limit);
        hits
    }
}

#[derive(Debug, Default)]
pub struct ContactBook {
    pub contacts: HashMap<String, Contact>,
    by_phone: HashMap<String, String>,
}

impl ContactBook {
    pub fn insert(&mut self, c: Contact) {
        for p in &c.phones {
            self.by_phone.insert(phone_key(p), c.uid.clone());
        }
        self.contacts.insert(c.uid.clone(), c);
    }

    pub fn remove(&mut self, uid: &str) {
        if let Some(c) = self.contacts.remove(uid) {
            for p in &c.phones {
                if self.by_phone.get(&phone_key(p)).is_some_and(|u| u == uid) {
                    self.by_phone.remove(&phone_key(p));
                }
            }
        }
    }

    pub fn lookup(&self, address: &str) -> Option<&Contact> {
        self.by_phone
            .get(&phone_key(address))
            .and_then(|uid| self.contacts.get(uid))
    }

    pub fn display_name(&self, address: &str) -> String {
        self.lookup(address)
            .map(|c| c.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| address.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SMS_TYPE_INBOX;

    fn msg(thread: i64, uid: i64, date: i64, body: &str, addr: &str) -> SmsMessage {
        SmsMessage {
            uid,
            thread_id: thread,
            date,
            body: body.into(),
            addresses: vec![addr.into()],
            kind: SMS_TYPE_INBOX,
            read: false,
            event: 1,
            sub_id: -1,
            attachments: vec![],
        }
    }

    #[test]
    fn conversations_sorted_with_names() {
        let mut s = MessageStore::default();
        let changed = s.insert([
            msg(1, 1, 10, "old", "+14155550100"),
            msg(2, 2, 20, "new", "555"),
        ]);
        assert_eq!(changed.len(), 2);
        assert!(s.insert([msg(1, 1, 10, "old", "+14155550100")]).is_empty());
        let mut book = ContactBook::default();
        book.insert(Contact {
            uid: "a".into(),
            name: "Jane".into(),
            phones: vec!["(415) 555-0100".into()],
            photo: None,
        });
        let convs = s.conversations(&book);
        assert_eq!(convs[0].thread_id, 2);
        assert_eq!(convs[1].display_name, "Jane");
        assert!(convs[1].unread);
        assert_eq!(s.search("OLD", 10).len(), 1);
    }
}
