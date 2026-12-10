//! The secret values a run read, kept only while it runs, so what it leaves
//! in the event log can be rid of them. A slip is what this catches (a
//! script that copies its settings into an event), not a script that means
//! to leak: a value it transformed is not found.

use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::events::Envelope;

/// What stands where a secret's value was: letters only, so a URI that had
/// the value is still one.
const REDACTED: &str = "REDACTED";

/// The shortest value looked for: replacing a shorter one wherever it stands
/// would spoil text that only happens to have it.
const SHORTEST: usize = 8;

/// Shared by every run of one tree: a value one of them read may reach an
/// event another one makes.
#[derive(Clone, Default)]
pub struct SecretsRead(Arc<Mutex<Vec<String>>>);

/// Never its values.
impl std::fmt::Debug for SecretsRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretsRead")
    }
}

impl SecretsRead {
    /// Remember every text in `value`.
    pub fn add(&self, value: &Value) {
        match value {
            Value::String(text) if text.len() >= SHORTEST => {
                let mut texts = self.texts();
                // As it stands, and as it reads inside JSON kept as text.
                let quoted = value.to_string();
                for text in [text.as_str(), &quoted[1..quoted.len() - 1]] {
                    if !texts.iter().any(|known| known == text) {
                        texts.push(text.to_owned());
                    }
                }
                // One may hold another: the longest goes first.
                texts.sort_by_key(|text| std::cmp::Reverse(text.len()));
            }
            Value::Array(items) => items.iter().for_each(|item| self.add(item)),
            Value::Object(fields) => fields.values().for_each(|field| self.add(field)),
            _ => {}
        }
    }

    /// `event` with each value read replaced wherever it stands; `None` when
    /// it has none of them.
    pub fn redacted(&self, event: &Envelope) -> Option<Envelope> {
        let texts = self.texts();
        let mut clean = event.clone();
        let mut found = false;
        let mut redact = |text: &mut String| {
            for secret in texts.iter() {
                if text.contains(secret.as_str()) {
                    *text = text.replace(secret.as_str(), REDACTED);
                    found = true;
                }
            }
        };
        each_text(&mut clean.payload, &mut redact);
        clean.subject.iter_mut().for_each(&mut redact);
        clean.dedupe_key.iter_mut().for_each(&mut redact);
        found.then_some(clean)
    }

    fn texts(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }
}

/// Each text in `value`, its objects' keys too.
fn each_text(value: &mut Value, change: &mut impl FnMut(&mut String)) {
    match value {
        Value::String(text) => change(text),
        Value::Array(items) => items.iter_mut().for_each(|item| each_text(item, change)),
        Value::Object(fields) => {
            *fields = std::mem::take(fields)
                .into_iter()
                .map(|(mut key, mut field)| {
                    change(&mut key);
                    each_text(&mut field, change);
                    (key, field)
                })
                .collect();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(payload: Value) -> Envelope {
        Envelope::new("test.thing.happened", 1, "test", payload).unwrap()
    }

    #[test]
    fn a_value_read_is_replaced_wherever_it_stands_in_an_event() {
        let read = SecretsRead::default();
        read.add(&json!("tok\"en-12345"));
        let mut e = event(json!({
            "title": "Bearer tok\"en-12345!",
            "deep": [{ "tok\"en-12345": 1 }],
            "as_text": json!({ "token": "tok\"en-12345" }).to_string(),
            "other": "stays",
        }));
        e.subject = vec!["x:tok\"en-12345".into()];
        e.dedupe_key = Some("k:tok\"en-12345".into());
        let clean = read.redacted(&e).unwrap();
        assert_eq!(
            clean.payload,
            json!({
                "title": "Bearer REDACTED!",
                "deep": [{ "REDACTED": 1 }],
                "as_text": "{\"token\":\"REDACTED\"}",
                "other": "stays",
            })
        );
        assert_eq!(clean.subject, ["x:REDACTED"]);
        assert_eq!(clean.dedupe_key.as_deref(), Some("k:REDACTED"));
        assert_eq!(clean.id, e.id);
    }

    #[test]
    fn a_secret_within_another_leaves_no_rest_of_the_longer_one() {
        let read = SecretsRead::default();
        read.add(&json!({ "short": "abcdefgh", "long": ["abcdefgh-ijkl"] }));
        let clean = read.redacted(&event(json!({ "a": "abcdefgh-ijkl" })));
        assert_eq!(clean.unwrap().payload, json!({ "a": "REDACTED" }));
    }

    /// `1` or `main` as a secret would spoil every event that has it.
    #[test]
    fn an_event_without_the_value_is_as_it_was_and_a_short_one_is_not_looked_for() {
        let read = SecretsRead::default();
        read.add(&json!("main"));
        read.add(&Value::Null);
        read.add(&json!("token-12345"));
        assert!(read.redacted(&event(json!({ "branch": "main" }))).is_none());
        assert!(!format!("{read:?}").contains("token-12345"));
    }
}
