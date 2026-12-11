//! The session's event log: one JSON object per line in `events.jsonl`, from the lab and from every process's console.

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

pub struct EventLog {
    file: Mutex<File>,
    write_error: OnceLock<std::io::Error>,
    console_gap: OnceLock<String>,
    started: Instant,
}

pub fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

impl EventLog {
    pub fn create(path: &Path) -> Result<EventLog> {
        let file =
            File::options().create(true).append(true).open(path).with_context(|| format!("open {}", path.display()))?;
        Ok(EventLog {
            file: Mutex::new(file),
            write_error: OnceLock::new(),
            console_gap: OnceLock::new(),
            started: Instant::now(),
        })
    }

    /// Log an event from `source` (`lab`, `server`, `client0`, ...) of `kind`, with `fields`.
    pub fn emit(&self, source: &str, kind: &str, fields: Value) {
        self.emit_at(source, kind, fields, now_ms(), Instant::now());
    }

    fn emit_at(&self, source: &str, kind: &str, fields: Value, wall_ms: u128, at: Instant) {
        let mut object = Map::new();
        object.insert("t_ms".into(), json!(wall_ms as u64));
        object.insert("since_ms".into(), json!(at.saturating_duration_since(self.started).as_millis() as u64));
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
        let written = match self.file.lock() {
            Ok(mut file) => file.write_all(line.as_bytes()).and_then(|()| file.flush()),
            Err(_) => Err(std::io::Error::other("event log writer lock poisoned")),
        };
        if let Err(error) = written {
            let _ = self.write_error.set(error);
        }
    }

    /// Keep the first console coverage gap even if subsequent whole lines are recovered.
    pub(super) fn note_console_gap(&self, source: &str, reason: &str) {
        if self.console_gap.set(format!("{source}: {reason}")).is_ok() {
            self.emit(source, "console-evidence-gap", json!({ "reason": reason }));
        }
    }

    pub fn console_gap(&self) -> Option<&str> {
        self.console_gap.get().map(String::as_str)
    }

    /// The first incomplete archive write, retained even if later writes succeed.
    pub fn write_error(&self) -> Option<&std::io::Error> {
        self.write_error.get()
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
    fn event_archive_first_write_failure_is_sticky_after_a_later_success() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        std::fs::write(&path, "").unwrap();
        let log = EventLog {
            file: Mutex::new(File::open(&path).unwrap()),
            write_error: OnceLock::new(),
            console_gap: OnceLock::new(),
            started: Instant::now(),
        };
        assert!(log.write_error().is_none());
        log.emit("lab", "lost", json!({}));
        let first = log.write_error().unwrap().to_string();
        *log.file.lock().unwrap() = File::options().append(true).open(&path).unwrap();
        log.emit("lab", "session-end", json!({}));
        let row: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(row["kind"], "session-end");
        assert_eq!(log.write_error().unwrap().to_string(), first);
    }

    #[test]
    fn event_elapsed_time_ignores_wall_clock_corrections() {
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let log = EventLog::create(&path).unwrap();
        let origin = 1_700_000_000_000_u64;
        let stamps = [(origin + 250, 250), (origin - 10_000, 500), (origin + 100_000, 750)];
        for (wall_ms, elapsed_ms) in stamps {
            log.emit_at(
                "server",
                "sample",
                json!({ "t_ms": 70, "since_ms": 90, "source": "override", "kind": "override" }),
                u128::from(wall_ms),
                log.started + Duration::from_millis(elapsed_ms),
            );
        }
        let raw = std::fs::read_to_string(&path).unwrap();
        let rows: Vec<Value> = raw.lines().map(|row| serde_json::from_str(row).unwrap()).collect();
        assert_eq!(rows.len(), stamps.len());
        for (row, (wall_ms, elapsed_ms)) in rows.iter().zip(stamps) {
            assert_eq!(
                *row,
                json!({ "t_ms": wall_ms, "since_ms": elapsed_ms, "source": "server", "kind": "sample",
                    "field_t_ms": 70, "field_since_ms": 90, "field_source": "override", "field_kind": "override" }),
            );
        }
    }

    #[test]
    fn console_coverage_stays_unqualified_after_later_events() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let log = EventLog::create(&path).unwrap();
        log.note_console_gap("client0", "oversized console line");
        log.emit("client0", "ack", json!({ "ok": true }));
        log.note_console_gap("client0", "a later read problem");
        let rows = std::fs::read_to_string(&path).unwrap();
        assert_eq!(rows.lines().count(), 2);
        assert_eq!(log.console_gap(), Some("client0: oversized console line"));
        assert!(rows.contains("console-evidence-gap"));
        assert!(rows.contains(r#""kind":"ack""#));
        assert!(log.write_error().is_none());
    }

    #[test]
    fn poisoned_event_writer_records_incomplete_archive() {
        let dir = tempfile::tempdir().unwrap();
        let log = EventLog::create(&dir.path().join("events.jsonl")).unwrap();
        assert!(
            std::panic::catch_unwind(|| {
                let _writer = log.file.lock().unwrap();
                panic!("test poison");
            })
            .is_err()
        );
        log.emit("lab", "session-end", json!({}));
        assert_eq!(log.write_error().unwrap().to_string(), "event log writer lock poisoned");
    }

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
