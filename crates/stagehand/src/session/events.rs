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
    let mut out = Map::new();
    for word in text.split_whitespace() {
        if let Some((k, v)) = word.split_once('=')
            && !k.is_empty()
        {
            let value = match v {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                _ => match v.parse::<f64>() {
                    Ok(n) if n.is_finite() => json!(n),
                    _ => json!(v),
                },
            };
            out.insert(k.to_string(), value);
        }
    }
    out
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
            let mut p = header.splitn(5, ' ');
            let seq: u64 = p.next()?.parse().ok()?;
            let update: u64 = p.next()?.parse().ok()?;
            let hours: f64 = p.next()?.parse().ok()?;
            if !hours.is_finite() {
                return None;
            }
            let kind = p.next()?.to_owned();
            let mut fields = fields(p.next().unwrap_or_default());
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
