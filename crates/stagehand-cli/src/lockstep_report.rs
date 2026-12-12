//! Check the agent's worker-bypass warnings after the fixed-tick client has stopped.

use anyhow::{Context, Result, bail, ensure};
use stagehand::verify::{Check, Status};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::time::Instant;

const NAME: &str = "fixed tick lockstep";
const RAW: &str = "client0.log";
const CONSOLE: &str = "client0-full.log";
const MAX_LINE: u64 = 1 << 20;

pub(crate) fn pending(dir: &Path) -> Check {
    Check {
        name: NAME.into(),
        status: Status::NotRun,
        detail: "awaiting the completed client's evidence from an otherwise passing run".into(),
        seconds: 0.0,
        log: Some(dir.join(RAW)),
    }
}

pub(crate) fn verify(dir: &Path) -> Check {
    let started = Instant::now();
    let mut check = pending(dir);
    let result = inspect(&dir.join(RAW), true).and_then(|()| inspect(&dir.join(CONSOLE), false));
    (check.status, check.detail) = match result {
        Ok(()) => (Status::Passed, "no fixed-clock refusal or worker bypass was recorded".into()),
        Err(error) => (Status::Failed, format!("{error:#}")),
    };
    check.seconds = started.elapsed().as_secs_f64();
    check
}

fn inspect(path: &Path, needs_start: bool) -> Result<()> {
    let result = || -> Result<()> {
        let mut input = BufReader::new(File::open(path)?);
        let mut bytes = Vec::new();
        let mut saw_start = false;
        loop {
            bytes.clear();
            // Keep memory bounded even if a client writes one long record.
            let size = (&mut input).take(MAX_LINE + 1).read_until(b'\n', &mut bytes)?;
            if size == 0 {
                break;
            }
            ensure!(size as u64 <= MAX_LINE, "a line exceeds {MAX_LINE} bytes");
            let line = String::from_utf8_lossy(&bytes);
            let line = line.trim_end_matches(['\r', '\n']);
            let line = if line.starts_with("LOG  : ") {
                line.split_once("> ").map_or(line, |(_, message)| message)
            } else {
                line
            };
            if let Some(message) = line.strip_prefix("STAGEHAND agent ") {
                saw_start |= message.starts_with("clock=fixed step_ns=");
                if (message.starts_with("lockstep: ") && message.ends_with("; the frame goes on without it"))
                    || message == "lockstep: worker released during a stalled game clock"
                    || (message.starts_with("refused ") && message.ends_with("; the fixed clock is off"))
                {
                    bail!("{line}");
                }
            }
        }
        ensure!(!needs_start || saw_start, "the agent's fixed-clock start record is missing");
        Ok(())
    };
    result().with_context(|| format!("verify fixed tick lockstep from {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const POSITIVE: &str = "STAGEHAND agent clock=fixed step_ns=16666666 rate=0.0 display=none dice=17\n";
    const BYPASS: &str =
        "STAGEHAND agent lockstep: Path Finder still at work after 5000 ms; the frame goes on without it";
    const REFUSAL: &str = "STAGEHAND agent refused zombie/changing: fixed-tick hook mismatch; the fixed clock is off";

    #[test]
    fn an_otherwise_passing_run_needs_both_logs_and_the_positive_fixed_start() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let raw = dir.join(RAW);
        let console = dir.join(CONSOLE);
        assert_eq!(pending(dir).status, Status::NotRun);
        assert_eq!(verify(dir).status, Status::Failed);
        std::fs::write(&raw, POSITIVE).unwrap();
        assert_eq!(verify(dir).status, Status::Failed);
        std::fs::write(&console, "").unwrap();
        assert_eq!(verify(dir).status, Status::Passed);
        std::fs::write(&raw, "ordinary startup\n").unwrap();
        let check = verify(dir);
        assert_eq!(check.status, Status::Failed);
        assert!(check.detail.contains("start record is missing"), "{check:?}");
    }

    #[test]
    fn accepts_unrelated_output_but_not_a_late_bypass_or_refusal_in_either_owned_log() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let raw = dir.join(RAW);
        let console = dir.join(CONSOLE);
        std::fs::write(&console, "").unwrap();
        std::fs::write(&raw, format!("{POSITIVE}note: {BYPASS}\n")).unwrap();
        assert_eq!(verify(dir).status, Status::Passed);
        for marker in [BYPASS, REFUSAL, "STAGEHAND agent lockstep: worker released during a stalled game clock"] {
            std::fs::write(&raw, format!("{POSITIVE}last command already passed\n{marker}\r\n")).unwrap();
            let check = verify(dir);
            assert_eq!(check.status, Status::Failed);
            assert!(check.detail.contains(marker), "{check:?}");
            std::fs::write(&raw, POSITIVE).unwrap();
            std::fs::write(&console, format!("LOG  : General f:0> {marker}\n")).unwrap();
            let check = verify(dir);
            assert_eq!(check.status, Status::Failed);
            assert!(check.detail.contains(CONSOLE) && check.detail.contains(marker), "{check:?}");
            std::fs::write(&console, "").unwrap();
        }
    }

    #[test]
    fn bounds_line_memory_and_fails_closed() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        std::fs::write(dir.join(RAW), POSITIVE).unwrap();
        std::fs::write(dir.join(CONSOLE), vec![b'a'; MAX_LINE as usize + 1]).unwrap();
        let check = verify(dir);
        assert_eq!(check.status, Status::Failed);
        assert!(check.detail.contains("a line exceeds"), "{check:?}");
    }
}
