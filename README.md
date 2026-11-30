# stagehand

stagehand is a shared, Rust-first lab for Project Zomboid (Build 42) mods. It stages the scenes a mod is tested in: the game's own dedicated server and a headless client, fixtures that set up the world, scenarios and their judges, the game's own Kahlua interpreter for unit runs, and the packaging that ships. It keeps every project's lab to the same limits on the machine they share. In-game fixtures stay Lua, because the game runs only Lua; everything around them is Rust.

The design is in [docs/design.md](docs/design.md). This first stage is the machine governor, game discovery and the verifier core. Sessions, fixtures, scenarios, Kahlua runs, lint and packaging come next, in that order. The fast Lua runtime is a repository of its own.

## Install

From a checkout:

```sh
cargo install --path crates/stagehand-cli
```

That puts `stagehand` in `~/.cargo/bin`.

## Commands

- `stagehand hold -- <command> [args...]` runs a command under the machine's limits. A heavy run (a game session or a JVM tool) first takes a heavy slot of the machine-wide lock, and any other lock files configured, and starts only once enough memory is available. `--light` skips the slot and the start gate, which suits a build. Every run is kept to the configured CPUs at the configured priority and watched by the memory guards. `--profile <name>` holds the run to a named profile of the machine's configuration instead of its own limits. `--no-wait`, `--wait-max <s>` and `--deadline <s>` bound the wait and the run.
- `stagehand status [--profile <name>]` shows the limits (as a profile sets them, if one is named), the profiles there are, the memory available now, whether a heavy run could start, how firmly limits can be held on this machine, and who holds the lock.
- `stagehand game [--game <dir>]` finds the installed game: in `--game`, else in `$PZ_GAME_DIR`, else in the Steam libraries that `libraryfolders.vdf` lists.

`hold` exits with the command's own status. It exits with 75 when the run did not start (`NOT RUN`, with the reason) or the guard stopped it (`STOPPED`, with the reason), and with 130 when it was interrupted. A 75 is the machine's doing, not the run's, so a script may try again later.

## The machine's limits

The limits are the user's, kept in `machine.toml` in the user's own configuration folder, never in a repository: `~/.config/stagehand/machine.toml` on Linux, `~/Library/Application Support/stagehand/machine.toml` on macOS, `%APPDATA%\stagehand\machine.toml` on Windows, or the file `$STAGEHAND_MACHINE` names. Every key is optional; these are the defaults:

```toml
enforce = "auto"            # "auto": the strongest mechanism the platform has; "soft": the watchdog alone

[memory]                    # GiB available, as the OS reports it (Linux: MemAvailable)
start_above_gib = 14        # a heavy run starts only above this
stop_below_gib = 8          # below this, everything the lab started is asked to end, then killed after grace_s
kill_below_gib = 5          # below this, everything the lab started is killed at once
# run_max_gib = 10          # the most one run's whole process tree may use (no cap by default)
on_low = "wait"             # a heavy run short of memory waits ("wait") or does not run ("fail")
poll_ms = 1000
grace_s = 20

[cpu]
cores = "0,1"               # CPUs every run is kept to
nice = 19                   # Unix niceness

[locks]
heavy_slots = 1             # heavy runs at once, across every project on the machine
extra = []                  # other tools' lock files (taken with flock or LockFileEx) to honour too

# Named profiles: limits for one kind of run, each over the machine's own, chosen with `hold --profile <name>`.
# They live in this file only, so only the user can loosen the machine's limits, and only for the runs they name.
# [profiles.arena]
# start_above_gib = 6
# stop_below_gib = 3
# kill_below_gib = 3
# run_max_gib = 2           # also grace_s, cores and nice
```

How firmly each platform holds the limits:

| Platform | Memory cap | CPUs and priority | A run's whole tree |
|---|---|---|---|
| Linux with a systemd user manager | the kernel: a transient scope with `MemoryMax` (a margin above `run_max_gib`) and no swap, plus the watchdog | `sched_setaffinity`, `setpriority` | its own process group, ended with the lab (`PR_SET_PDEATHSIG`) |
| Linux without systemd | the watchdog | `sched_setaffinity`, `setpriority` | its own process group |
| macOS | the watchdog | priority only (macOS has no affinity) | its own process group |
| Windows | the watchdog (a job object is next) | not yet | the process tree the watchdog finds |

The lock is the operating system's own (`flock` on Unix, `LockFileEx` on Windows), so a holder that dies releases it. It lives in `$XDG_RUNTIME_DIR/stagehand` on Linux, the temporary folder on macOS, and `%LOCALAPPDATA%\stagehand\run` on Windows, or in `$STAGEHAND_RUN_DIR`. stagehand only ever stops processes it started itself, and it never accepts the game's terms.

## Developing

Build and test on two CPUs, as the lab itself keeps to them:

```sh
taskset -c 0,1 cargo test -j 2 -- --test-threads 2
```

The tests rehearse memory levels through `$STAGEHAND_AVAILABLE_FILE`, a file holding the GiB available, so they never depend on or press on the machine's real memory. See [AGENTS.md](AGENTS.md) for the project's rules.

## License

MIT
