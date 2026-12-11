//! Sample only the process leaders the session owns. VmHWM includes peaks between polls, up to the last read.
use super::{EventLog, guard};
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Instant;

#[derive(Default)]
pub(super) struct Resources {
    previous: BTreeMap<(u32, u64), (Instant, u64)>,
}

impl Resources {
    pub(super) fn sample(&mut self, log: &EventLog, groups: &[(u32, Option<u64>)]) {
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if hz <= 0 {
            return;
        }
        for &(pid, start) in groups {
            let Some(start) = start else { continue };
            if !guard::process_is_live(pid, start) {
                continue;
            }
            let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else { continue };
            let kib = |label| {
                status.lines().find_map(|line| line.strip_prefix(label))?.split_whitespace().next()?.parse::<u64>().ok()
            };
            let (Some(peak), Some(rss), Some(ticks)) = (kib("VmHWM:"), kib("VmRSS:"), guard::process_cpu_ticks(pid))
            else {
                continue;
            };
            let now = Instant::now();
            if !guard::process_is_live(pid, start) {
                continue;
            }
            let previous = self.previous.insert((pid, start), (now, ticks));
            let interval = previous.map(|(at, _)| now.duration_since(at).as_secs_f64());
            let cpu = previous.and_then(|(_, count)| ticks.checked_sub(count)).map(|n| n as f64 / hz as f64);
            log.emit(
                "lab",
                "process-sample",
                json!({
                    "pid": pid, "start": start, "rss_kib": rss, "peak_rss_kib": peak,
                    "interval_s": interval, "cpu_s": cpu,
                }),
            );
        }
    }
}
