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

use crate::session::{Interrupted, Session, Side};
use crate::verify::{Check, Status};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::Value;
use std::fs::File;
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
    /// Only an observation correlated to this command, starting before its dispatch.
    pub then_event: Option<EventWait>,
    pub expect: Option<String>,
    /// Match the full recorded reply, rather than a substring.
    pub expect_exact: Option<String>,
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
        let now = Instant::now();
        for (i, s) in self.steps.iter().enumerate() {
            let kinds =
                [s.send.is_some(), s.console.is_some(), s.speed.is_some(), s.wait_s.is_some(), s.event.is_some()];
            if s.then_event.is_some() && s.send.is_none() {
                bail!("step {}: then_event requires send", i + 1);
            }
            if s.then_event.is_some() && s.fails {
                bail!("step {}: then_event requires a successful send, not fails", i + 1);
            }
            // Predicates without a field would silently assert only the kind and source.
            for (label, event) in [("event", &s.event), ("then_event", &s.then_event)] {
                if let Some(event) = event
                    && event.field.as_deref().is_none_or(|field| field.trim().is_empty())
                {
                    for (name, present) in [
                        ("at_least", event.at_least.is_some()),
                        ("contains", event.contains.is_some()),
                        ("equals", event.equals.is_some()),
                    ] {
                        if present {
                            bail!("step {}: {label}.{name} requires a non-empty {label}.field", i + 1);
                        }
                    }
                }
            }
            if kinds.iter().filter(|k| **k).count() != 1 {
                bail!("step {} must be exactly one of send, console, speed, wait_s or event", i + 1);
            }
            if s.send.is_none() {
                if s.expect.is_some() {
                    bail!("step {}: expect requires send", i + 1);
                }
                if s.fails {
                    bail!("step {}: fails requires send", i + 1);
                }
            }
            if s.expect_exact.is_some() {
                if s.expect.is_some() {
                    bail!("step {}: expect and expect_exact are mutually exclusive", i + 1);
                }
                if s.send.is_none() {
                    bail!("step {}: expect_exact requires send", i + 1);
                }
            }
            for (field, seconds) in [("wait_s", s.wait_s), ("timeout_s", s.timeout_s)] {
                if let Some(seconds) = seconds
                    && Duration::try_from_secs_f64(seconds)
                        .ok()
                        .and_then(|duration| now.checked_add(duration))
                        .is_none()
                {
                    bail!(
                        "step {} {field} must be finite, non-negative seconds that fit a timer, not {seconds:?}",
                        i + 1
                    );
                }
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

fn equals(actual: &Value, expected: &Value) -> bool {
    if actual == expected {
        return true;
    }
    // An integer and an exact floating representation can agree; don't round a large integer to f64.
    let (integer, decimal) = if actual.is_f64() { (expected, actual) } else { (actual, expected) };
    integer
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
    let value = wait.field.as_deref().filter(|field| !field.trim().is_empty()).and_then(|field| event.get(field));
    let Some(value) = value else {
        return wait.at_least.is_none() && wait.contains.is_none() && wait.equals.is_none();
    };
    if wait.equals.as_ref().is_some_and(|expected| !equals(value, expected)) {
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

/// Bound the work between passes through the session's health check, even when the log keeps growing.
const EVENT_BATCH_BYTES: usize = 64 * 1024;
/// One log row may be large, but a malformed stream without a newline must not use unlimited memory.
const EVENT_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Follow only newly written bytes of the session's append-only log.
struct EventTail {
    input: File,
    offset: u64,
    frame: Vec<u8>,
    skip_prefix: bool,
}

impl EventTail {
    fn open(log: &Path, from: u64) -> Result<Self> {
        let mut input = File::open(log)?;
        // A step started in the middle of a record must not replay that record when it becomes complete.
        let skip_prefix = if from == 0 {
            false
        } else {
            input.seek(SeekFrom::Start(from - 1))?;
            let mut previous = [0];
            input.read_exact(&mut previous)?;
            previous[0] != b'\n'
        };
        Ok(Self { input, offset: from, frame: Vec::new(), skip_prefix })
    }

    /// Return the first complete matching row, and whether another batch of already-written bytes remains.
    fn poll(&mut self, wait: &EventWait, command: Option<(&str, u64)>) -> Result<(Option<Value>, bool)> {
        let end = self.input.metadata()?.len();
        let unread = end.checked_sub(self.offset).context("the event log was truncated while waiting")?;
        if unread == 0 {
            return Ok((None, false));
        }
        let n = unread.min(EVENT_BATCH_BYTES as u64) as usize;
        let mut batch = [0; EVENT_BATCH_BYTES];
        self.input.read_exact(&mut batch[..n])?;
        self.offset += n as u64;
        for bytes in batch[..n].split_inclusive(|&b| b == b'\n') {
            let complete = bytes.ends_with(b"\n");
            if self.skip_prefix {
                self.skip_prefix = !complete;
                continue;
            }
            anyhow::ensure!(
                self.frame.len() + bytes.len() <= EVENT_FRAME_BYTES,
                "an event log row exceeds {EVENT_FRAME_BYTES} bytes"
            );
            self.frame.extend_from_slice(bytes);
            if complete {
                let event = serde_json::from_slice::<Value>(&self.frame).ok();
                self.frame.clear();
                if let Some(event) = event.filter(|event| {
                    matches(event, wait)
                        && command.is_none_or(|(source, seq)| {
                            event["command_observation"].as_bool() == Some(true)
                                && event["source"].as_str() == Some(source)
                                && event["seq"].as_u64() == Some(seq)
                        })
                }) {
                    return Ok((Some(event), false));
                }
            }
        }
        Ok((None, self.offset < end))
    }
}

/// Wait until an event of the session's log written after byte `from` matches `wait`.
fn await_event(
    log: &Path,
    from: u64,
    wait: &EventWait,
    timeout: Duration,
    command: Option<(&str, u64)>,
    mut health: impl FnMut() -> Result<()>,
) -> Result<Value> {
    let deadline = Instant::now() + timeout;
    let mut tail = EventTail::open(log, from).with_context(|| format!("open event log {}", log.display()))?;
    loop {
        health()?;
        let (event, more) = tail.poll(wait, command).with_context(|| format!("read event log {}", log.display()))?;
        if let Some(event) = event {
            return Ok(event);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            if let Some((source, seq)) = command {
                bail!("no correlated `{}` observation from {source} for command {seq}", wait.kind);
            }
            bail!("no `{}` event within {} s", wait.kind, timeout.as_secs());
        }
        if !more {
            std::thread::sleep(left.min(Duration::from_millis(200)));
        }
    }
}

fn step(session: &mut Session, s: &Step) -> Result<(bool, String)> {
    session.health()?;
    let timeout = Duration::from_secs_f64(s.timeout_s.unwrap_or(60.0));
    if let Some(send) = &s.send {
        let (target, line) = send.split_once(' ').context("send is `<target> <line>`")?;
        let side = Side::parse(target).with_context(|| format!("no target `{target}` (server, client<N>)"))?;
        let log = session.dir.join("events.jsonl");
        let started = Instant::now();
        let from = s.then_event.as_ref().map(|_| std::fs::metadata(&log).map(|stat| stat.len())).transpose()?;
        let ack = session.send(side, line, timeout)?;
        let shown =
            format!("{} {} ({} ms)", if ack.ok { "ok" } else { "fail" }, ack.result, ack.round_trip.as_millis());
        if ack.ok == s.fails {
            return Ok((false, format!("expected {}: {shown}", if s.fails { "a failure" } else { "ok" })));
        }
        if let Some(expect) = &s.expect_exact
            && ack.result.as_str() != expect.as_str()
        {
            return Ok((false, format!("expected exactly {expect:?}, got {shown}")));
        }
        if let Some(expect) = &s.expect
            && !ack.result.contains(expect.as_str())
        {
            return Ok((false, format!("no `{expect}` in: {shown}")));
        }
        if let (Some(from), Some(wait)) = (from, &s.then_event) {
            let sender = side.source();
            let source = wait.source.as_deref().unwrap_or(&sender);
            let event = await_event(
                &log,
                from,
                wait,
                timeout.saturating_sub(started.elapsed()),
                Some((source, ack.seq)),
                || session.health(),
            )?;
            return Ok((true, format!("{shown}; {event}")));
        }
        return Ok((true, shown));
    }
    if let Some(line) = &s.console {
        session.console(line)?;
        return Ok((true, "sent".into()));
    }
    if let Some(n) = s.speed {
        let ack = session.speed(n)?;
        return Ok((ack.ok, ack.result));
    }
    if let Some(w) = s.wait_s {
        let duration = Duration::from_secs_f64(w);
        let started = Instant::now();
        loop {
            session.health()?;
            let left = duration.saturating_sub(started.elapsed());
            if left.is_zero() {
                return Ok((true, String::new()));
            }
            std::thread::sleep(left.min(Duration::from_millis(200)));
        }
    }
    if let Some(wait) = &s.event {
        s.check_clients(session.clients)?;
        let log = session.dir.join("events.jsonl");
        let from = std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
        let event = await_event(&log, from, wait, timeout, None, || session.health())?;
        return Ok((true, event.to_string()));
    }
    bail!("an empty step")
}

/// Play `scenario` in `session`: one check per step, every step after a failed one NOT RUN, and a check for the whole
/// scenario first. A step the session could not carry out (it was stopped, a process ended) is STOPPED.
pub fn run(session: &mut Session, scenario: &Scenario) -> Vec<Check> {
    run_with_reuse(session, scenario, false)
}

/// A session used by independently reset rounds must close if an earlier command might still be in flight.
pub fn run_reused(session: &mut Session, scenario: &Scenario) -> Vec<Check> {
    run_with_reuse(session, scenario, true)
}

fn run_with_reuse(session: &mut Session, scenario: &Scenario, reuse: bool) -> Vec<Check> {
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
        let outcome = if reuse && session.pending_ack().is_some() {
            Err(anyhow::anyhow!("an earlier mailbox dispatch is still unacknowledged"))
        } else {
            step(session, s)
        };
        // Keep dispatch certainty separate from the health/error precedence. A fatal or poisoned health check
        // can supersede an error but cannot settle a command that already reached the mailbox.
        let pending = if reuse { session.pending_ack() } else { None };
        let outcome = session.health().and(outcome);
        let (status, detail) = if let Some(pending) = pending {
            stopped = true;
            let text = outcome.err().map_or_else(|| "no matching acknowledgement".into(), |e| format!("{e:#}"));
            (
                Status::Stopped,
                format!(
                    "command may still be pending on {} (sequence {}); cannot reuse this session: {text}",
                    pending.side.source(),
                    pending.seq
                ),
            )
        } else {
            match outcome {
                Ok((true, detail)) => (Status::Passed, detail),
                Ok((false, detail)) => {
                    failed = true;
                    (Status::Failed, detail)
                }
                Err(e) => {
                    let text = format!("{e:#}");
                    if e.is::<Interrupted>() || text.contains("stopped") || text.contains("exited") {
                        stopped = true;
                        (Status::Stopped, text)
                    } else {
                        failed = true;
                        (Status::Failed, text)
                    }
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
    fn a_correlated_wait_cannot_borrow_another_sources_or_an_earlier_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let earlier =
            "{\"kind\":\"measured\",\"command_observation\":true,\"source\":\"client0\",\"seq\":9,\"good\":true}\n";
        let later = concat!(
            "{\"kind\":\"measured\",\"command_observation\":true,\"source\":\"client1\",\"seq\":9,\"good\":true}\n",
            "{\"kind\":\"measured\",\"command_observation\":true,\"source\":\"client0\",\"seq\":8,\"good\":true}\n",
            "{\"kind\":\"measured\",\"command_observation\":true,\"source\":\"client0\",\"seq\":9,\"good\":false}\n",
        );
        std::fs::write(&path, format!("{earlier}{later}")).unwrap();
        let mut wait = EventWait {
            kind: "measured".into(),
            source: None,
            field: Some("good".into()),
            at_least: None,
            contains: None,
            equals: Some(Value::Bool(true)),
        };
        let f = |wait: &EventWait| {
            await_event(&path, earlier.len() as u64, wait, Duration::ZERO, Some(("client0", 9)), || Ok(()))
        };
        assert!(f(&wait).unwrap_err().to_string().contains("no correlated"));
        wait.equals = Some(Value::Bool(false));
        assert_eq!(f(&wait).unwrap()["good"], false);
    }

    #[test]
    fn contains_null_needs_an_explicit_field_value() {
        let wait = EventWait {
            kind: "beat".into(),
            source: Some("client0".into()),
            field: Some("actor".into()),
            at_least: None,
            contains: Some("null".into()),
            equals: None,
        };
        let missing = serde_json::json!({ "kind": "beat", "source": "client0" });
        let null = serde_json::json!({ "kind": "beat", "source": "client0", "actor": null });
        let text = serde_json::json!({ "kind": "beat", "source": "client0", "actor": "actor is null" });
        assert!(!matches(&missing, &wait), "an absent field is not a JSON null");
        assert!(matches(&null, &wait), "explicit JSON null still has its text representation");
        assert!(matches(&text, &wait), "text values still use substring matching");
        assert!(!matches(&null, &EventWait { field: None, ..wait.clone() }));
        let empty = serde_json::json!({ "kind": "beat", "source": "client0", "": null });
        assert!(!matches(&empty, &EventWait { field: Some(String::new()), ..wait.clone() }));
        assert!(
            matches(&missing, &EventWait { contains: None, ..wait }),
            "an unused field does not affect the selector"
        );
    }

    fn client_beat() -> EventWait {
        EventWait {
            kind: "beat".into(),
            source: Some("client0".into()),
            field: None,
            at_least: None,
            contains: None,
            equals: None,
        }
    }

    #[test]
    fn a_wait_uses_only_complete_rows_appended_after_it_started() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        let old = b"{\"kind\":\"beat\",\"source\":\"client0\",\"seq\":1}\n{\"kind\":\"beat\",\"source\":\"client0\",\"seq\":2";
        std::fs::write(&log, old).unwrap();
        let mut append = File::options().append(true).open(&log).unwrap();
        let wanted = "{\"kind\":\"beat\",\"source\":\"client0\",\"seq\":5,\"label\":\"café\"}\n";
        let cut = wanted.find('é').unwrap() + 1;
        let mut polls = 0;
        let event = await_event(&log, old.len() as u64, &client_beat(), Duration::from_secs(10), None, || {
            polls += 1;
            match polls {
                1 => append.write_all(b"}\n{\"kind\":\"beat\",\"source\":\"client0\",\"seq\":3}")?,
                2 => {
                    append.write_all(b" not JSON\n{\"kind\":\"beat\",\"source\":\"server\",\"seq\":4}\n")?;
                    append.write_all(&wanted.as_bytes()[..cut])?;
                }
                3 => append.write_all(&wanted.as_bytes()[cut..])?,
                _ => bail!("a complete matching row was already appended"),
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(polls, 3);
        assert_eq!(event["seq"], 5);
        assert_eq!(event["label"], "café");
    }

    #[test]
    fn a_wait_batches_backlog_and_does_not_replay_a_truncated_log() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        let wrong = b"{\"kind\":\"beat\",\"source\":\"server\"}\n";
        let backlog = wrong.repeat(EVENT_BATCH_BYTES / wrong.len() + 2);
        std::fs::write(&log, &backlog).unwrap();
        let mut tail = EventTail::open(&log, 0).unwrap();
        assert_eq!(tail.poll(&client_beat(), None).unwrap(), (None, true));
        assert_eq!(tail.offset, EVENT_BATCH_BYTES as u64);
        assert_eq!(tail.poll(&client_beat(), None).unwrap(), (None, false));
        assert_eq!(tail.offset, backlog.len() as u64);

        std::fs::write(&log, b"{\"kind\":\"beat\",\"source\":\"client0\"}\n").unwrap();
        let error = tail.poll(&client_beat(), None).unwrap_err().to_string();
        assert!(error.contains("event log was truncated"), "{error}");
    }

    #[test]
    fn a_wait_bounds_a_single_unterminated_row() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("events.jsonl");
        File::create(&log).unwrap().set_len((EVENT_FRAME_BYTES + 1) as u64).unwrap();
        let mut tail = EventTail::open(&log, 0).unwrap();
        let wait = client_beat();
        for _ in 0..EVENT_FRAME_BYTES / EVENT_BATCH_BYTES {
            assert_eq!(tail.poll(&wait, None).unwrap(), (None, true));
        }
        let error = tail.poll(&wait, None).unwrap_err().to_string();
        assert!(error.contains("event log row exceeds"), "{error}");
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

    #[test]
    fn an_exact_expectation_requires_send_and_excludes_substring_mode() {
        let parse =
            |step: &str| -> Scenario { toml::from_str(&format!("name = 'exact mode'\n[[step]]\n{step}")).unwrap() };
        let both = parse("send = 'server ping'\nexpect = '0'\nexpect_exact = '10'");
        assert!(both.check().unwrap_err().to_string().contains("mutually exclusive"));
        let no_send = parse("wait_s = 0\nexpect_exact = '0'");
        assert!(no_send.check().unwrap_err().to_string().contains("expect_exact requires send"));
        assert!(parse("send = 'server ping'\nexpect_exact = ''").check().is_ok());
    }
}
