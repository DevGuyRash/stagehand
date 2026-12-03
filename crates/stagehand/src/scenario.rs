//! Scenarios written as data (TOML), for mods with no Rust of their own: steps sent to a running session, each judged,
//! and the run ending in the same report every check does.
//!
//! ```toml
//! name = "fed for a day"
//! [[step]]
//! send = "server stat HUNGER 0.6"     # `<target> <line>`: server, client<N>
//! expect = "HUNGER=0.6"               # the answer must hold this (and be ok, unless `fails = true`)
//! [[step]]
//! speed = 100                         # the world's clock a hundred times as fast
//! [[step]]
//! event = { kind = "beat", source = "client0", field = "multiplier", at_least = 50 }
//! timeout_s = 30
//! ```

use crate::session::{Session, Side};
use crate::verify::{Check, Status};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub name: String,
    pub session: Option<crate::session::Roster>,
    #[serde(default)]
    pub summary: String,
    /// Play every step even after one fails (each is judged on its own): for a smoke test whose steps do not build on
    /// one another. A session that stopped still ends the run.
    #[serde(default)]
    pub keep_going: bool,
    #[serde(default, rename = "step")]
    pub steps: Vec<Step>,
}

/// One step: exactly one of `send`, `console`, `speed`, `wait_s` or `event`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub name: Option<String>,
    pub send: Option<String>,
    /// An observation of this command, including one reported before its acknowledgement.
    pub then_event: Option<EventWait>,
    pub expect: Option<String>,
    #[serde(default)]
    pub fails: bool,
    pub console: Option<String>,
    pub speed: Option<u64>,
    pub wait_s: Option<f64>,
    pub event: Option<EventWait>,
    pub timeout_s: Option<f64>,
}

/// An event to wait for in the session's log, from the time the step starts.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventWait {
    pub kind: String,
    pub source: Option<String>,
    pub field: Option<String>,
    pub at_least: Option<f64>,
    pub contains: Option<String>,
    pub equals: Option<Value>,
}

impl Scenario {
    pub fn read(path: &Path) -> Result<Scenario> {
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let scenario: Scenario = toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        scenario.check().with_context(|| format!("check {}", path.display()))?;
        Ok(scenario)
    }

    pub fn check(&self) -> Result<()> {
        for (i, s) in self.steps.iter().enumerate() {
            let kinds =
                [s.send.is_some(), s.console.is_some(), s.speed.is_some(), s.wait_s.is_some(), s.event.is_some()];
            if kinds.iter().filter(|k| **k).count() != 1 {
                bail!("step {} must be exactly one of send, console, speed, wait_s or event", i + 1);
            }
            for wait in s.event.iter().chain(s.then_event.iter()) {
                if wait.equals.is_some() && wait.field.is_none() {
                    bail!("step {}: equals requires a field", i + 1);
                }
            }
            if s.then_event.is_some() && s.send.is_none() {
                bail!("step {}: then_event requires send", i + 1);
            }
        }
        Ok(())
    }

    /// Check the session has the clients this scenario addresses before starting the game.
    pub fn check_clients(&self, clients: u32) -> Result<()> {
        for (i, step) in self.steps.iter().enumerate() {
            step.check_clients(clients).with_context(|| format!("scenario {:?}, step {}", self.name, i + 1))?;
        }
        Ok(())
    }
}

impl Step {
    fn check_clients(&self, clients: u32) -> Result<()> {
        if let Some(side) =
            self.send.as_deref().and_then(|s| s.split_once(' ')).and_then(|(target, _)| Side::parse(target))
        {
            side.check_clients(clients)?;
        }
        for source in self.event.iter().chain(self.then_event.iter()).filter_map(|wait| wait.source.as_deref()) {
            // Event sources are literal labels. Only the game's canonical labels identify its processes.
            if let Some(side) = Side::parse(source).filter(|side| side.source() == source) {
                side.check_clients(clients)?;
            }
        }
        Ok(())
    }

    pub fn label(&self, index: usize) -> String {
        if let Some(name) = &self.name {
            return name.clone();
        }
        let what = if let Some(s) = &self.send {
            s.clone()
        } else if let Some(c) = &self.console {
            format!("console {c}")
        } else if let Some(n) = self.speed {
            format!("speed {n}")
        } else if let Some(w) = self.wait_s {
            format!("wait {w} s")
        } else if let Some(e) = &self.event {
            format!("event {}", e.kind)
        } else {
            String::new()
        };
        format!("{}. {what}", index + 1)
    }
}

fn equal(actual: &Value, expected: &Value) -> bool {
    if actual == expected {
        return true;
    }
    // An integer and a float may name the same value. Converting the integer to f64 would lose high bits.
    let (whole, decimal) = if actual.is_f64() { (expected, actual) } else { (actual, expected) };
    whole
        .as_number()
        .and_then(|n| n.as_i128())
        .zip(decimal.as_f64().filter(|_| decimal.is_f64()))
        .is_some_and(|(n, f)| f.fract() == 0.0 && f as i128 == n)
}

fn matches(event: &Value, wait: &EventWait) -> bool {
    if event["kind"].as_str() != Some(wait.kind.as_str()) {
        return false;
    }
    if let Some(source) = &wait.source
        && event["source"].as_str() != Some(source.as_str())
    {
        return false;
    }
    let Some(field) = &wait.field else { return true };
    let value = &event[field.as_str()];
    if let Some(expected) = &wait.equals
        && !event.get(field).is_some_and(|actual| equal(actual, expected))
    {
        return false;
    }
    if let Some(min) = wait.at_least
        && !value.as_f64().is_some_and(|v| v >= min)
    {
        return false;
    }
    if let Some(text) = &wait.contains {
        let shown = value.as_str().map(str::to_string).unwrap_or_else(|| value.to_string());
        if !shown.contains(text.as_str()) {
            return false;
        }
    }
    true
}

/// Wait until an event of the session's log written after byte `from` matches `wait`.
fn await_event(
    log: &Path,
    from: u64,
    wait: &EventWait,
    command: Option<(&str, u64)>,
    timeout: Duration,
) -> Result<Value> {
    let deadline = Instant::now() + timeout;
    let mut reader = std::fs::File::open(log)?;
    reader.seek(SeekFrom::Start(from))?;
    let mut pending = Vec::new();
    loop {
        reader.read_to_end(&mut pending)?;
        if let Some(last) = pending.iter().rposition(|byte| *byte == b'\n') {
            for line in pending[..last].split(|byte| *byte == b'\n') {
                if let Ok(event) = serde_json::from_slice::<Value>(line)
                    && command
                        .is_none_or(|(source, seq)| event["source"] == source && event["seq"].as_u64() == Some(seq))
                    && matches(&event, wait)
                {
                    return Ok(event);
                }
            }
            pending.drain(..=last);
        }
        if Instant::now() > deadline {
            bail!("no `{}` event within {} s", wait.kind, timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn step(session: &mut Session, s: &Step) -> Result<(bool, String)> {
    let timeout = Duration::from_secs_f64(s.timeout_s.unwrap_or(60.0));
    if let Some(send) = &s.send {
        let (target, line) = send.split_once(' ').context("send is `<target> <line>`")?;
        let side = Side::parse(target).with_context(|| format!("no target `{target}` (server, client<N>)"))?;
        let log = session.dir.join("events.jsonl");
        let from = if s.then_event.is_some() { Some(std::fs::metadata(&log)?.len()) } else { None };
        let started = Instant::now();
        let ack = session.send(side, line, timeout)?;
        let shown =
            format!("{} {} ({} ms)", if ack.ok { "ok" } else { "fail" }, ack.result, ack.round_trip.as_millis());
        if ack.ok == s.fails {
            return Ok((false, format!("expected {}: {shown}", if s.fails { "a failure" } else { "ok" })));
        }
        if let Some(expect) = &s.expect
            && !ack.result.contains(expect.as_str())
        {
            return Ok((false, format!("no `{expect}` in: {shown}")));
        }
        if let (Some(from), Some(wait)) = (from, &s.then_event) {
            let sender = side.source();
            let source = wait.source.as_deref().unwrap_or(&sender);
            let matched =
                await_event(&log, from, wait, Some((source, ack.seq)), timeout.saturating_sub(started.elapsed()))?;
            return Ok((true, format!("{shown}; {matched}")));
        }
        return Ok((true, shown));
    }
    if let Some(line) = &s.console {
        session.console(line)?;
        return Ok((true, "sent".into()));
    }
    if let Some(n) = s.speed {
        let ack = session.speed(n)?;
        // The server's own clock must then say it runs at about that speed (within a factor of two).
        let reported =
            ack.result.split_whitespace().find_map(|w| w.strip_prefix("true=")).and_then(|v| v.parse::<f64>().ok());
        let near = reported.is_some_and(|r| r >= n as f64 / 2.0 && r <= n as f64 * 2.0);
        return Ok((ack.ok && near, ack.result));
    }
    if let Some(w) = s.wait_s {
        std::thread::sleep(Duration::from_secs_f64(w));
        return Ok((true, String::new()));
    }
    if let Some(wait) = &s.event {
        s.check_clients(session.clients)?;
        let log = session.dir.join("events.jsonl");
        let from = std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
        let event = await_event(&log, from, wait, None, timeout)?;
        return Ok((true, event.to_string()));
    }
    bail!("an empty step")
}

/// Play `scenario` in `session`: one check per step, every step after a failed one NOT RUN, and a check for the whole
/// scenario first. A step the session could not carry out (it was stopped, a process ended) is STOPPED.
pub fn run(session: &mut Session, scenario: &Scenario) -> Vec<Check> {
    let mut checks = Vec::new();
    let started = Instant::now();
    let mut failed = false;
    let mut stopped = false;
    for (i, s) in scenario.steps.iter().enumerate() {
        let name = format!("{} / {}", scenario.name, s.label(i));
        if stopped || (failed && !scenario.keep_going) {
            checks.push(Check {
                name,
                status: Status::NotRun,
                detail: "an earlier step did not pass".into(),
                seconds: 0.0,
                log: None,
            });
            continue;
        }
        let at = Instant::now();
        let outcome = step(session, s).and_then(|r| session.health().map(|_| r));
        let (status, detail) = match outcome {
            Ok((true, detail)) => (Status::Passed, detail),
            Ok((false, detail)) => {
                failed = true;
                (Status::Failed, detail)
            }
            Err(e) => {
                let text = format!("{e:#}");
                if text.contains("stopped") || text.contains("exited") {
                    stopped = true;
                    (Status::Stopped, text)
                } else {
                    failed = true;
                    (Status::Failed, text)
                }
            }
        };
        session.log.emit("lab", "step", serde_json::json!({ "scenario": scenario.name, "step": s.label(i), "status": status.word(), "detail": detail }));
        checks.push(Check { name, status, detail, seconds: at.elapsed().as_secs_f64(), log: None });
    }
    let status = if stopped {
        Status::Stopped
    } else if failed {
        Status::Failed
    } else {
        Status::Passed
    };
    let whole = Check {
        name: scenario.name.clone(),
        status,
        detail: scenario.summary.clone(),
        seconds: started.elapsed().as_secs_f64(),
        log: None,
    };
    let mut out = vec![whole];
    out.extend(checks);
    out
}

/// The lab's own scenario: every built-in ability on both sides, the clock's speed and drawing as little as the game
/// lets it.
pub fn selftest() -> Scenario {
    let scenario: Scenario = toml::from_str(include_str!("selftest.toml")).expect("the built-in selftest parses");
    scenario.check().expect("the built-in selftest is well formed");
    scenario
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_cannot_claim_an_earlier_or_unrelated_observation() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        let earlier = "{\"kind\":\"stock\",\"source\":\"client1\",\"seq\":42,\"count\":1}\n";
        let later = concat!(
            "{\"kind\":\"stock\",\"source\":\"client1\",\"seq\":41,\"count\":1}\n",
            "{\"kind\":\"stock\",\"source\":\"client0\",\"seq\":42,\"count\":1}\n",
            "{\"kind\":\"stock\",\"source\":\"client1\",\"seq\":42,\"count\":2}\n",
        );
        std::fs::write(&log, format!("{earlier}{later}")).unwrap();
        let wait = |count| EventWait {
            kind: "stock".into(),
            field: Some("count".into()),
            equals: Some(Value::from(count)),
            source: None,
            contains: None,
            at_least: None,
        };
        let read = |count| await_event(&log, earlier.len() as u64, &wait(count), Some(("client1", 42)), Duration::ZERO);
        assert!(read(1_i64).is_err(), "the previous recording, preceding command and other client cannot match");
        assert_eq!(read(2).unwrap()["count"], 2);
    }

    #[test]
    fn exact_field_matches_preserve_numeric_precision_and_string_identity() {
        let a = serde_json::json!(9_007_199_254_740_992_u64);
        let b = serde_json::json!(9_007_199_254_740_993_u64);
        assert!(!equal(&a, &b));
        assert!(!equal(&b, &serde_json::json!(9_007_199_254_740_992.0)));
        assert!(equal(&serde_json::json!(1.0), &serde_json::json!(1)));
        assert!(!equal(&serde_json::json!("1"), &serde_json::json!(1)));
    }

    #[test]
    fn a_step_is_exactly_one_thing_and_events_match_by_kind_source_and_field() {
        assert!(!selftest().steps.is_empty());
        let bad: Scenario = toml::from_str("name = \"x\"\n[[step]]\nsend = \"server ping\"\nwait_s = 1\n").unwrap();
        assert!(bad.check().is_err());
        let beat: Value =
            serde_json::json!({ "kind": "beat", "source": "client0", "multiplier": 998.0, "side": "client" });
        let wait = |field: &str, at_least: Option<f64>, contains: Option<&str>| EventWait {
            kind: "beat".into(),
            source: Some("client0".into()),
            field: Some(field.into()),
            at_least,
            contains: contains.map(str::to_string),
            equals: None,
        };
        assert!(matches(&beat, &wait("multiplier", Some(100.0), None)));
        assert!(!matches(&beat, &wait("multiplier", Some(1000.0), None)));
        assert!(matches(&beat, &wait("side", None, Some("cli"))));
        assert!(!matches(&beat, &EventWait { source: Some("server".into()), ..wait("side", None, None) }));
        assert!(selftest().keep_going, "the selftest reports every step");
    }
}
