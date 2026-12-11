//! The session's event log: one JSON object per line in `events.jsonl`, from the lab and from every process's console.

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

pub struct EventLog {
    file: Mutex<File>,
    started_ms: u128,
}

pub fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

impl EventLog {
    pub fn create(path: &Path) -> Result<EventLog> {
        let file =
            File::options().create(true).append(true).open(path).with_context(|| format!("open {}", path.display()))?;
        Ok(EventLog { file: Mutex::new(file), started_ms: now_ms() })
    }

    /// Log an event from `source` (`lab`, `server`, `client0`, ...) of `kind`, with `fields`.
    pub fn emit(&self, source: &str, kind: &str, fields: Value) {
        let now = now_ms();
        let mut object = Map::new();
        object.insert("t_ms".into(), json!(now as u64));
        object.insert("since_ms".into(), json!(now.saturating_sub(self.started_ms) as u64));
        object.insert("source".into(), json!(source));
        object.insert("kind".into(), json!(kind));
        if let Value::Object(more) = fields {
            for (k, v) in more {
                // A field never takes the place of the event's own time, source or kind.
                let k = if matches!(k.as_str(), "t_ms" | "since_ms" | "source" | "kind") {
                    format!("field_{k}")
                } else {
                    k
                };
                object.insert(k, v);
            }
        }
        let line = Value::Object(object).to_string() + "\n";
        if let Ok(mut file) = self.file.lock() {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
    }
}

/// Return the fixture field as a number, treating a boolean (or its spelling in older logs) as 1 or 0.
pub fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(*b)),
        Value::String(s) if s == "true" => Some(1.0),
        Value::String(s) if s == "false" => Some(0.0),
        _ => None,
    }
}

/// The fields of a fixture's unquoted `key=value` text. Boolean tokens and finite numbers take precedence
/// over strings because the text protocol gives them the same spelling.
pub fn fields(text: &str) -> Map<String, Value> {
    parse_fields(text, false).expect("legacy fields never fail to parse")
}

fn observation_string(text: &str) -> Option<Value> {
    let mut bytes = text.bytes();
    let mut decoded = Vec::with_capacity(text.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)? as u8;
            let low = char::from(bytes.next()?).to_digit(16)? as u8;
            decoded.push(high * 16 + low);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).ok().map(Value::String)
}

fn parse_fields(text: &str, typed: bool) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    // The typed wire escapes ASCII separators, not Unicode text like a non-breaking space.
    for word in text.split(|ch: char| if typed { ch.is_ascii_whitespace() } else { ch.is_whitespace() }) {
        if let Some((k, v)) = word.split_once('=')
            && !k.is_empty()
        {
            let value = match v {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                _ if typed && v.starts_with("s:") => observation_string(&v[2..])?,
                _ => typed
                    .then(|| {
                        v.parse::<i64>().ok().map(|n| json!(n)).or_else(|| v.parse::<u64>().ok().map(|n| json!(n)))
                    })
                    .flatten()
                    .or_else(|| v.parse::<f64>().ok().filter(|n| n.is_finite()).map(|n| json!(n)))
                    .unwrap_or_else(|| json!(v)),
            };
            out.insert(k.to_string(), value);
        }
    }
    Some(out)
}

/// What one `[STAGEHAND]` console line says.
#[derive(Debug, Clone, PartialEq)]
pub enum Said {
    Ack { seq: u64, ok: bool, verb: String, result: String },
    Event { kind: String, text: String },
    Observation { kind: String, fields: Map<String, Value> },
    Ready(String),
    Other(String),
}

/// The fixture's message in a console line (the game prefixes its own log fields), if the line holds one.
pub fn parse(line: &str) -> Option<Said> {
    let at = line.find("[STAGEHAND] ")?;
    let message = line[at + "[STAGEHAND] ".len()..].trim_end_matches(['\r', '\n']);
    let message = if message.starts_with("OBS ") { message } else { message.trim_end() };
    let mut words = message.splitn(2, ' ');
    let head = words.next().unwrap_or("");
    let rest = words.next().unwrap_or("");
    Some(match head {
        "ACK" => {
            let mut p = rest.splitn(4, ' ');
            let seq = p.next().and_then(|s| s.parse().ok())?;
            let ok = match p.next()? {
                "ok" => true,
                "fail" => false,
                _ => return None,
            };
            let verb = p.next().unwrap_or("").to_string();
            let result = p.next().unwrap_or("").to_string();
            Said::Ack { seq, ok, verb, result }
        }
        "EV" => {
            let mut p = rest.splitn(2, ' ');
            Said::Event { kind: p.next().unwrap_or("").to_string(), text: p.next().unwrap_or("").to_string() }
        }
        "OBS" => {
            let (header, actor) = rest.split_once('\t').map_or((rest, None), |(header, actor)| (header, Some(actor)));
            let mut parts = header.splitn(5, ' ');
            let seq: u64 = parts.next()?.parse().ok()?;
            let update: u64 = parts.next()?.parse().ok()?;
            let hours: f64 = parts.next()?.parse().ok()?;
            if seq == 0 || !hours.is_finite() {
                return None;
            }
            let kind = parts.next()?.to_owned();
            if kind.is_empty() || kind.chars().any(char::is_whitespace) {
                return None;
            }
            let mut fields = parse_fields(parts.next().unwrap_or_default(), true)?;
            fields.insert("command_observation".into(), json!(true));
            fields.insert("seq".into(), json!(seq));
            fields.insert("update".into(), json!(update));
            fields.insert("world_age_hours".into(), json!(hours));
            fields.remove("actor");
            if let Some(actor) = actor {
                fields.insert("actor".into(), json!(actor));
            }
            Said::Observation { kind, fields }
        }
        "READY" => Said::Ready(rest.to_string()),
        _ => Said::Other(message.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observations_keep_integer_precision_and_verbatim_optional_actor() {
        let line = "LOG f:0> [STAGEHAND] OBS 17 42 12.25 probe count=9007199254740993 actor=fake\tScout\u{a0}\r\n";
        let Some(Said::Observation { kind, fields }) = parse(line) else { panic!("no observation") };
        assert_eq!(kind, "probe");
        assert_eq!(fields["seq"].as_u64(), Some(17));
        assert_eq!(fields["update"].as_u64(), Some(42));
        assert_eq!(fields["count"].as_u64(), Some(9_007_199_254_740_993));
        assert_eq!(fields["world_age_hours"].as_f64(), Some(12.25));
        assert_eq!(fields["actor"], "Scout\u{a0}");
        let Some(Said::Observation { fields, .. }) = parse("[STAGEHAND] OBS 19 0 0 clock actor=fake") else {
            panic!("no actorless observation")
        };
        assert!(!fields.contains_key("actor"));
        assert_eq!(parse("[STAGEHAND] OBS 0 0 0 zero"), None);
        assert_eq!(parse("[STAGEHAND] OBS 19 0 NaN invalid"), None);
    }

    #[test]
    fn typed_string_fields_are_not_numbers_booleans_or_normalized_values() {
        let Some(Said::Observation { fields, .. }) = parse(
            "[STAGEHAND] OBS 17 8 1 probe literal=s:true numeric=s:42 phrase=s:a%20b%25\u{a0} real=true count=42 empty=s:",
        ) else {
            panic!("no observation")
        };
        assert_eq!(fields["literal"], "true");
        assert_eq!(fields["numeric"], "42");
        assert_eq!(fields["phrase"], "a b%\u{a0}");
        assert_eq!(fields["real"], true);
        assert_eq!(fields["count"].as_u64(), Some(42));
        assert_eq!(fields["empty"], "");
        assert!(parse("[STAGEHAND] OBS 17 8 1 probe literal=s:bad%X").is_none());
        assert!(parse("[STAGEHAND] OBS 17 8 1 probe literal=s:bad%FF").is_none());
        let old = super::fields("literal=true numeric=42 phrase=a_b");
        assert_eq!(old["literal"], true);
        assert_eq!(old["numeric"].as_f64(), Some(42.0));
    }

    #[test]
    fn fixture_lines_are_read_through_the_games_own_prefix() {
        let line = "LOG  : General     f:0, t:1764488000000> [STAGEHAND] ACK 17 ok tp 10.0,20.0,0";
        assert_eq!(parse(line), Some(Said::Ack { seq: 17, ok: true, verb: "tp".into(), result: "10.0,20.0,0".into() }));
        assert_eq!(
            parse("[STAGEHAND] ACK 3 fail lua error: boom here"),
            Some(Said::Ack { seq: 3, ok: false, verb: "lua".into(), result: "error: boom here".into() })
        );
        assert_eq!(
            parse("[STAGEHAND] EV beat fps=58 hour=9.500 side=client"),
            Some(Said::Event { kind: "beat".into(), text: "fps=58 hour=9.500 side=client".into() })
        );
        assert_eq!(parse("[STAGEHAND] READY x=1"), Some(Said::Ready("x=1".into())));
        assert_eq!(parse("nothing here"), None);
        assert_eq!(parse("[STAGEHAND] ACK 17 pending"), None, "an answer is ok or fail");
        let f = fields("fps=58 hour=9.500 side=client");
        assert_eq!((f["fps"].as_f64(), f["side"].as_str()), (Some(58.0), Some("client")));
    }
}
