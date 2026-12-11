//! The synchronous reply window for one command on the owned dedicated server's stdout.

use anyhow::{Result, bail};
use std::io::{Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

const BATCH_BYTES: usize = 16 * 1024;
const MAX_LINE_BYTES: usize = 8 * 1024;

pub(super) struct ConsoleConfirmation<R> {
    input: R,
    pending: Vec<u8>,
    discard_to_newline: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Polled {
    Match,
    Backlog,
    CaughtUp,
}

impl<R: Read + Seek> ConsoleConfirmation<R> {
    /// Start before dispatch to catch an immediate reply, but never treat a preexisting row's suffix as new.
    pub(super) fn at_end(mut input: R) -> Result<Self> {
        let end = input.seek(SeekFrom::End(0))?;
        let mut last = *b"\n";
        if end > 0 {
            input.seek(SeekFrom::Start(end - 1))?;
            input.read_exact(&mut last)?;
        }
        Ok(Self { input, pending: Vec::new(), discard_to_newline: last[0] != b'\n' })
    }
}

impl<R: Read> ConsoleConfirmation<R> {
    /// Never read beyond one batch without returning to the health and timer checks.
    fn poll(&mut self, expected: &str) -> Result<Polled> {
        let mut batch = [0; BATCH_BYTES];
        let count = match self.input.read(&mut batch) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return Ok(Polled::Backlog),
            result => result?,
        };
        for part in batch[..count].split_inclusive(|&byte| byte == b'\n') {
            let complete = part.ends_with(b"\n");
            if self.discard_to_newline {
                self.discard_to_newline = !complete;
                continue;
            }
            if part.len() > MAX_LINE_BYTES - self.pending.len() {
                self.pending.clear();
                self.discard_to_newline = !complete;
                continue;
            }
            let needed = self.pending.len() + part.len();
            if needed > self.pending.capacity() {
                self.pending.reserve_exact(needed - self.pending.len());
            }
            self.pending.extend_from_slice(part);
            if complete {
                let matched = std::str::from_utf8(&self.pending).is_ok_and(|line| line.trim_end().ends_with(expected));
                self.pending.clear();
                if matched {
                    return Ok(Polled::Match);
                }
            }
        }
        Ok(if count == batch.len() { Polled::Backlog } else { Polled::CaughtUp })
    }

    pub(super) fn wait(
        &mut self,
        expected: &str,
        deadline: Instant,
        timeout: Duration,
        mut health: impl FnMut() -> Result<()>,
        mut now: impl FnMut() -> Instant,
    ) -> Result<()> {
        let mut remaining = || -> Result<Duration> {
            let left = deadline.saturating_duration_since(now());
            if left.is_zero() {
                bail!("server did not report {expected:?} within {} s", timeout.as_secs());
            }
            Ok(left)
        };
        loop {
            health()?;
            remaining()?;
            let polled = self.poll(expected)?;
            if polled == Polled::Match {
                health()?;
            }
            // A raw log line carries no trusted arrival time. If we cannot finish observing it before cutoff,
            // decline the confirmation rather than accept a late read (even if the scan started on time).
            let left = remaining()?;
            match polled {
                Polled::Match => return Ok(()),
                Polled::Backlog => {}
                Polled::CaughtUp => std::thread::sleep(left.min(Duration::from_millis(100))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const NOTICE: &str = "controlled reply";
    const TIMEOUT: Duration = Duration::from_secs(5);

    fn log(bytes: &[u8]) -> ConsoleConfirmation<Cursor<Vec<u8>>> {
        ConsoleConfirmation::at_end(Cursor::new(bytes.to_vec())).unwrap()
    }

    fn append(log: &mut ConsoleConfirmation<Cursor<Vec<u8>>>, bytes: &[u8]) {
        log.input.get_mut().extend_from_slice(bytes);
    }

    fn deadline_clock(deadline: Instant) -> impl FnMut() -> Instant {
        let mut calls = 0;
        move || {
            calls += 1;
            if calls == 1 { deadline - Duration::from_millis(1) } else { deadline }
        }
    }

    #[test]
    fn a_matching_continuation_of_an_older_partial_line_is_not_a_new_reply() {
        let mut log = log(b"older partial line: ");
        append(&mut log, b"controlled reply\n");
        let deadline = Instant::now() + TIMEOUT;
        let error = log.wait(NOTICE, deadline, TIMEOUT, || Ok(()), deadline_clock(deadline)).unwrap_err();
        assert!(error.to_string().contains("did not report"));
    }

    #[test]
    fn a_matching_line_observed_only_at_the_cutoff_does_not_confirm() {
        let mut log = log(b"complete older row\n");
        append(&mut log, b"received: controlled reply\n");
        let deadline = Instant::now() + TIMEOUT;
        let error = log.wait(NOTICE, deadline, TIMEOUT, || Ok(()), deadline_clock(deadline)).unwrap_err();
        assert!(error.to_string().contains("did not report"));
    }

    #[test]
    fn a_complete_new_matching_line_before_the_cutoff_is_confirmed() {
        let mut log = log(b"old row: controlled reply\n");
        append(&mut log, b"new row: controlled reply \r\n");
        let now = Instant::now();
        log.wait(NOTICE, now + TIMEOUT, TIMEOUT, || Ok(()), || now).unwrap();
    }

    #[test]
    fn an_oversized_row_cannot_confirm_but_a_subsequent_split_reply_can() {
        let mut log = log(b"");
        append(&mut log, &vec![b'x'; BATCH_BYTES * 3]);
        append(&mut log, b"controlled reply\nnew row: controlled ");
        for at in 1..=3 {
            assert_eq!(log.poll(NOTICE).unwrap(), Polled::Backlog);
            assert_eq!(log.input.position() as usize, at * BATCH_BYTES);
            assert!(log.pending.len() <= MAX_LINE_BYTES);
            assert!(log.pending.capacity() <= MAX_LINE_BYTES);
        }
        assert_eq!(log.poll(NOTICE).unwrap(), Polled::CaughtUp, "discard the long row's matching suffix and wait");
        assert_eq!(log.pending, b"new row: controlled ");
        append(&mut log, b"reply\n");
        assert_eq!(log.poll(NOTICE).unwrap(), Polled::Match);
    }

    #[test]
    fn a_full_backlog_cannot_skip_health_checks() {
        struct Noise(usize);
        impl Read for Noise {
            fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
                assert_eq!(bytes.len(), BATCH_BYTES);
                self.0 += 1;
                assert!(self.0 <= 3, "too many reads without a health check");
                bytes.fill(b'a');
                Ok(bytes.len())
            }
        }
        let mut log = ConsoleConfirmation { input: Noise(0), pending: Vec::new(), discard_to_newline: false };
        let now = Instant::now();
        let mut checks = 0;
        let health = || -> Result<()> {
            checks += 1;
            if checks == 3 {
                bail!("controlled stop");
            }
            Ok(())
        };
        let error = log.wait(NOTICE, now + TIMEOUT, TIMEOUT, health, || now).unwrap_err();
        assert_eq!(checks, 3);
        assert_eq!(log.input.0, 2);
        assert_eq!(error.to_string(), "controlled stop");
    }

    #[test]
    fn a_matching_reply_still_cannot_confirm_for_an_unhealthy_server() {
        let mut log = log(b"");
        append(&mut log, b"controlled reply\n");
        let now = Instant::now();
        let mut checked = false;
        let health = || -> Result<()> {
            if std::mem::replace(&mut checked, true) {
                bail!("controlled exit");
            }
            Ok(())
        };
        let error = log.wait(NOTICE, now + TIMEOUT, TIMEOUT, health, || now).unwrap_err();
        assert_eq!(error.to_string(), "controlled exit");
    }
}
