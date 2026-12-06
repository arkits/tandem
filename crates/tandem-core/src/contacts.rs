//! Minimal vCard parsing and phone-number matching.

use std::sync::Arc;

use base64::Engine;

use crate::model::Contact;

/// Unfold RFC 6350 continuation lines.
fn unfold(vcard: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in vcard.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if (line.starts_with(' ') || line.starts_with('\t')) && !out.is_empty() {
            out.last_mut().unwrap().push_str(&line[1..]);
        } else {
            out.push(line.to_string());
        }
    }
    out
}

fn unescape(v: &str) -> String {
    v.replace("\\n", "\n")
        .replace("\\,", ",")
        .replace("\\;", ";")
        .replace("\\\\", "\\")
}

pub fn parse_vcard(uid: &str, vcard: &str) -> Contact {
    let mut name = String::new();
    let mut n_field = String::new();
    let mut phones = Vec::new();
    let mut photo = None;
    for line in unfold(vcard) {
        let Some((head, value)) = line.split_once(':') else {
            continue;
        };
        let mut parts = head.split(';');
        let prop = parts.next().unwrap_or("").to_ascii_uppercase();
        // Strip "item1." style groups.
        let prop = prop.rsplit('.').next().unwrap_or("").to_string();
        match prop.as_str() {
            "FN" => name = unescape(value),
            "N" => n_field = unescape(value),
            "TEL" => {
                let v = value.trim().trim_start_matches("tel:").to_string();
                if !v.is_empty() {
                    phones.push(v);
                }
            }
            "PHOTO" => {
                let data = value
                    .split_once("base64,")
                    .map(|(_, d)| d)
                    .unwrap_or(value)
                    .trim();
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) {
                    photo = Some(Arc::new(bytes));
                }
            }
            _ => {}
        }
    }
    if name.is_empty() {
        let mut p = n_field.split(';');
        let family = p.next().unwrap_or("");
        let given = p.next().unwrap_or("");
        name = format!("{given} {family}").trim().to_string();
    }
    Contact {
        uid: uid.to_string(),
        name,
        phones,
        photo,
    }
}

/// A comparable key for a phone number: its last 10 digits.
/// Non-numeric addresses (emails, short codes with letters) compare case-insensitively.
pub fn phone_key(address: &str) -> String {
    let digits: String = address.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 5 {
        digits[digits.len().saturating_sub(10)..].to_string()
    } else {
        address.trim().to_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_folded_vcard() {
        let v = "BEGIN:VCARD\r\nVERSION:2.1\r\nFN:Jane\r\n  Doe\r\nTEL;CELL:+1 (415) 555-0100\r\nPHOTO;ENCODING=BASE64;JPEG:aGVs\r\n bG8=\r\nEND:VCARD\r\n";
        let c = parse_vcard("7", v);
        assert_eq!(c.name, "Jane Doe");
        assert_eq!(c.phones, vec!["+1 (415) 555-0100"]);
        assert_eq!(
            c.photo.as_deref().map(|v| v.as_slice()),
            Some(&b"hello"[..])
        );
    }

    #[test]
    fn n_fallback() {
        let c = parse_vcard("1", "BEGIN:VCARD\nN:Doe;John;;;\nEND:VCARD");
        assert_eq!(c.name, "John Doe");
    }

    #[test]
    fn phone_keys_match() {
        assert_eq!(phone_key("+1 415-555-0100"), phone_key("(415) 555 0100"));
        assert_eq!(phone_key("AMAZON"), "amazon");
    }
}
