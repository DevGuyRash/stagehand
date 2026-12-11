//! Recovery for an orphaned session, without signalling a process group by a number that may have been reused.

use super::{ProcessIdentity, process_identity};
use anyhow::{Context, Result, bail, ensure};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

fn snapshot() -> Result<BTreeMap<u32, ProcessIdentity>> {
    let mut processes = BTreeMap::new();
    for entry in std::fs::read_dir("/proc").context("inspect recorded session processes")? {
        let name = entry?.file_name();
        if let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok())
            && let Some(process) = process_identity(pid)
        {
            processes.insert(pid, process);
        }
    }
    Ok(processes)
}

struct Member {
    pid: u32,
    fd: OwnedFd,
}

impl Member {
    fn pin(pid: u32, start: u64) -> Result<Option<Self>> {
        // A pidfd continues to identify the same kernel process after the leader goes away. Verify the member's
        // birth time after opening it, so PID reuse between the group snapshot and opening the fd cannot retarget us.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0u32) };
        if fd < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                return Ok(None);
            }
            return Err(error).with_context(|| format!("cannot safely identify recorded session process {pid}"));
        }
        let member = Self { pid, fd: unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) } };
        match process_identity(pid) {
            Some(process) if process.start == start && process.live => Ok(Some(member)),
            None if member.live()? => bail!("cannot verify the birth time of recorded session process {pid}"),
            _ => Ok(None),
        }
    }

    fn signal(&self, signal: libc::c_int) -> Result<()> {
        let rc = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.fd.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0u32,
            )
        };
        if rc < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error).with_context(|| format!("signal recorded session process {}", self.pid));
            }
        }
        Ok(())
    }

    fn live(&self) -> Result<bool> {
        let mut poll = libc::pollfd { fd: self.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        loop {
            match unsafe { libc::poll(&mut poll, 1, 0) } {
                0 => return Ok(true),
                1 if poll.revents & (libc::POLLIN | libc::POLLHUP) != 0 => return Ok(false),
                1 => bail!("cannot verify the exit of recorded session process {}: poll {}", self.pid, poll.revents),
                _ => {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error)
                            .with_context(|| format!("verify exit of recorded session process {}", self.pid));
                    }
                }
            }
        }
    }
}

fn wait_for_exit(mut members: Vec<Member>, grace: Duration) -> Result<Vec<Member>> {
    let deadline = Instant::now() + grace;
    loop {
        let mut live = Vec::new();
        for member in members {
            if member.live()? {
                live.push(member);
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if live.is_empty() || left.is_zero() {
            return Ok(live);
        }
        std::thread::sleep(left.min(Duration::from_millis(250)));
        members = live;
    }
}

/// A detached descendant is attributable only if each saved parent edge still leads through the same process.
fn lineage_matches(
    mut pid: u32,
    leader: u32,
    saved: &BTreeMap<u32, ProcessIdentity>,
    current: impl Fn(u32) -> Option<ProcessIdentity>,
) -> bool {
    for _ in 0..saved.len() {
        if pid == leader {
            return true;
        }
        let Some(before) = saved.get(&pid) else { return false };
        if !current(pid).is_some_and(|after| after.start == before.start && after.parent == before.parent) {
            return false;
        }
        pid = before.parent;
    }
    pid == leader
}

pub(crate) fn stop_groups(recorded: &[(u32, u64)]) -> Result<Vec<u32>> {
    if recorded.is_empty() {
        return Ok(Vec::new());
    }
    let leader_matches =
        |pid, start| process_identity(pid).is_some_and(|process| process.start == start && process.group == pid);
    let anchored: Vec<_> = recorded.iter().copied().filter(|&(pid, start)| leader_matches(pid, start)).collect();
    let processes = snapshot()?;
    let mut children = BTreeMap::<u32, Vec<u32>>::new();
    for (&pid, process) in &processes {
        // A live parent cannot be younger than its child. A recycled intermediate PID is not a tree edge.
        if processes.get(&process.parent).is_some_and(|parent| parent.start <= process.start) {
            children.entry(process.parent).or_default().push(pid);
        }
    }
    let mut captured = BTreeMap::new();
    let mut detached_unverified = Vec::new();
    let mut stopped = Vec::new();
    for (leader, start) in anchored {
        // Confirm it was the same leader throughout the snapshot. A zombie is still a valid identity anchor, but
        // is not itself a process to wait for. A leaderless group with living members cannot be trusted by number.
        if !leader_matches(leader, start) {
            continue;
        }
        let mut tree = BTreeSet::new();
        let mut pending = vec![leader];
        while let Some(pid) = pending.pop() {
            if tree.insert(pid)
                && let Some(kids) = children.get(&pid)
            {
                pending.extend(kids.iter().copied());
            }
        }
        let mut had_members = false;
        for (&pid, process) in &processes {
            if process.live && (process.group == leader || tree.contains(&pid)) {
                if process.group != leader
                    && (!lineage_matches(pid, leader, &processes, process_identity) || !leader_matches(leader, start))
                {
                    // An intermediate parent can exit and its PID be reused between two /proc reads.
                    detached_unverified.push((leader, pid, process.start));
                    continue;
                }
                had_members = true;
                if let std::collections::btree_map::Entry::Vacant(entry) = captured.entry(pid)
                    && let Some(member) = Member::pin(pid, process.start)?
                {
                    entry.insert(member);
                }
            }
        }
        if had_members {
            stopped.push(leader);
        }
    }
    let members: Vec<_> = captured.into_values().collect();
    for member in &members {
        member.signal(libc::SIGTERM)?;
    }
    let survivors = wait_for_exit(members, Duration::from_secs(20))?;
    for member in &survivors {
        member.signal(libc::SIGKILL)?;
    }
    let survivors = wait_for_exit(survivors, Duration::from_secs(2))?;
    ensure!(
        survivors.is_empty(),
        "recorded session process(es) {:?} did not exit after SIGKILL",
        survivors.iter().map(|member| member.pid).collect::<Vec<_>>()
    );
    // A group may have lost its leader before recovery could take a snapshot, or started an unobserved worker.
    // Verify that no such group still has a live member, but do not signal anyone without an ownership proof.
    let remaining = snapshot()?;
    let mut unverified: BTreeSet<_> = recorded
        .iter()
        .filter(|&&(pid, start)| {
            remaining.iter().any(|(&member, process)| {
                process.live && (process.group == pid || (member == pid && process.start == start))
            })
        })
        .map(|&(pid, _)| pid)
        .collect();
    unverified.extend(
        detached_unverified
            .into_iter()
            .filter(|&(_, pid, start)| remaining.get(&pid).is_some_and(|p| p.start == start && p.live))
            .map(|(leader, _, _)| leader),
    );
    ensure!(
        unverified.is_empty(),
        "cannot verify shutdown of recorded process group(s) {unverified:?}; unverified processes were left untouched"
    );
    Ok(stopped)
}

#[cfg(test)]
#[test]
fn a_detached_worker_has_to_keep_its_verified_parent_chain() {
    let identity = |parent, group, start| ProcessIdentity { parent, group, start, live: true };
    let saved = BTreeMap::from([(11, identity(1, 11, 100)), (22, identity(11, 11, 110)), (33, identity(22, 33, 120))]);
    let current = |pid| saved.get(&pid).map(|p| identity(p.parent, p.group, p.start));
    assert!(lineage_matches(33, 11, &saved, current));
    // Same numerical path, but now PID 22 names a different parent.
    assert!(!lineage_matches(33, 11, &saved, |pid| {
        if pid == 22 { Some(identity(11, 11, 130)) } else { current(pid) }
    }));
    // Same child, but reparented since the snapshot established ownership.
    assert!(!lineage_matches(33, 11, &saved, |pid| {
        if pid == 33 { Some(identity(1, 33, 120)) } else { current(pid) }
    }));
}
