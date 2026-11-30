# stagehand: design

This is the design stagehand is built to. It came out of a survey of how several Project Zomboid mods test themselves, and what they repeat. Every one of them had rebuilt the same pieces: install discovery, the game's own JVM with a disposable cache, a private display, a loopback server, a fixture mod that reads commands from a file, and a runner for the game's Kahlua interpreter. They all needed more control over the world than any one of them had: stats, injuries, skills, items and containers, vehicles, time and weather, several clients, UI by element, and long runs in a quiet world. None had a shared guard for the machine they all run on.

## Design

### The interpreter: interchangeable runtimes, one Kahlua profile, chosen by measurement

stagehand is Rust-first, and its fast Lua runtime is to be a Rust one if one measures up. So no runtime is settled up front. The runtimes sit behind one interface and are made to behave like Kahlua through one shared layer. The runtime is then chosen by running real mods' code under each one. The game's own Kahlua stays the judge and the measure of in-game cost.

- **One `Runtime` interface** in `stagehand-lua`. Each runtime can load a chunk, call into it, register Rust functions, and report the per-round fingerprint. A run names its runtime (`--runtime rilua|luna|piccolo|luajit|kahlua`).
- **One Kahlua profile, applied over any runtime.** What makes code behave as it does in the game lives here once, not inside a VM:
  - **Syntax gate:** every chunk is parsed with `full_moon` in Lua 5.1 mode before it is loaded, whatever the runtime. `goto`, LuaJIT's literals and Lua 5.2+ syntax fail in every runtime as they do in Kahlua. `full_moon` is also what selene and StyLua parse with.
  - **Environment:** only the globals the game and Kahlua define, read from the jar. `next` is absent, as Build 42 lacks it. There is no `ffi`, `bit`, `jit`, `io`, `os` or `debug`.
  - **Behaviour ported from Kahlua's own Java:** `table.sort` (so equal elements fall in Kahlua's order: ZedWatch's `town-wave` survives 9 of 10 under Kahlua but 7 under LuaJIT on identical code), number-to-string conversion, `string.format`, and the `math` functions. The last-bit differences in `atan2`, `sin`, `exp` and `pow` that tip ZedWatch's boundary comparisons are dealt with by giving every runtime Kahlua's implementation. Whether Kahlua calls `StrictMath` (fdlibm, which can be reproduced exactly in Rust) or `Math` (whose intrinsics may differ by a last bit even between JVMs) is read from the jar first. If it is `Math`, an exact match may be impossible, and the parity check will say where.
  - **Randomness and time:** `ZombRand`, `getTimestampMs` and `clock` come from the harness, seeded per round.
- **Parity check:** every hermetic round's fingerprint (ZedWatch's `fp=` already exists) is compared with Kahlua's. `stagehand confirm` plays the rounds, all or a sample, in the game's Kahlua and names the first scenario whose fingerprint differs.
- **Crash isolation follows the runtime.** Pure-Rust runtimes run one VM per worker thread, with panics caught per worker. The VM type need not be `Send`: luna's is not, and is pinned to its thread. A runtime with C in it (LuaJIT through `mlua`) runs one VM per worker process, so a C-side crash costs one worker, not the run. `--isolate` forces processes for any runtime.

The candidates, with what their own documentation says. None of this has been verified by running it.

| Runtime | What it is | For | Against |
|---|---|---|---|
| [rilua](https://docs.rs/crate/rilua/latest) | pure-Rust Lua 5.1.1 interpreter, aiming at behavioural equivalence with PUC-Rio 5.1.1; zero dependencies; Linux, macOS, Windows, wasm | the closest semantics to Kahlua's of any Rust runtime; the natural base for a Kahlua twin if one is needed | young (0.1.x); its own comparison puts it at about 1.7 times slower than PUC-Rio 5.1 |
| [luna-jit](https://docs.rs/crate/luna-jit/latest) | pure-Rust Lua 5.1 to 5.5 (5.5 primary) with a Cranelift JIT, and a zero-dependency interpreter in `luna-core` | the only pure-Rust candidate that claims speed near LuaJIT's | 5.1 is not its main dialect; its compiled loops skip the instruction budget; version numbering on docs.rs is inconsistent |
| piccolo | pure-Rust stackless VM, no JIT | safe stack and memory model | experimental; aims at PUC-like semantics, not 5.1 or Kahlua |
| LuaJIT through `mlua` (vendored) | C, the speed reference | fastest known (ZedWatch's arena: about 4 minutes against Kahlua's 40) | C toolchain, in-process crash risk; not Rust |
| Kahlua (the game's, in its JVM) | the judge | exact by definition | slowest; takes the one-JVM slot |

Two candidates were set aside: Lunacy (a hobby JIT) and ulua (Luau, not Lua 5.1).

**How the choice is made:** run ZedWatch's arena under each candidate with the Kahlua profile. Compare its per-scenario fingerprints with Kahlua's and its wall time with Kahlua's and LuaJIT's, then do the same on the other mods' unit suites. Pick the fastest runtime whose fingerprints all match Kahlua's. LuaJIT is measured as the baseline whether or not it ships. If no pure-Rust runtime matches, fork rilua into a Kahlua twin. If rilua matches but is too slow, look at luna's JIT, or a Cranelift tier over rilua's bytecode, for the hot paths. The bake-off needs only the `Runtime` interface, the profile and the harness, so it comes early in the build.

What the bake-off reads from ZedWatch's arena:

- Each scenario prints a line `ARENA <name> <profile> <s>/<n> survived ... fp=<n>`. Its format and what the fingerprint hashes stay fixed.
- With the two-worker runner these lines arrive in the order scenarios finish, not in catalog order, so the bake-off matches them by scenario name.
- Each worker's totals arrive as `ARENA part survived=.. total=.. bites=.. bitten=.. kills=.. spawned=.. ratchet=..`, with `ARENA part-above` and `ARENA part-failed` lines alongside. ZedWatch's `lab/src/kahlua.rs` adds them up.

### Repository layout (Cargo workspace, Rust-first)

Three crates are recommended rather than one per module, because three is the simplest split that serves:

- `crates/lab`, the library. It has these modules:
  - `machine`: the machine governor.
  - `game`: discovery, JVM recipes and the class-file reader.
  - `session`: server, clients, display, command channel, input and screenshots.
  - `kahlua`: the runner and unit tests in the game's interpreter.
  - `check`: selene, StyLua and the static gates.
  - `package`: build, manifest, reproducibility and allowlists.
  - `facts`: game-file readers, fingerprints and the `--check` protocol.
  - `harness`: hermetic rounds, fingerprints, ratchet, hunt, search and calibration plumbing.
  - `scenario`: the scenario model, the judge trait and runner.
  - `verify`: deadlines, markers and `report.json`.
- The Lua runtime is not in this workspace: the `Runtime` interface, the Kahlua profile, the runtime adapters, the parity check, the bake-off and any Kahlua twin are a repository of their own (its name is still to be chosen). `stagehand` depends on it by git tag.
- `crates/cli`, the one binary.
- `fixtures/`: the generic client and server fixture mods, written in Lua because the game runs only Lua.
- `lua/`: the test helpers, plus game doubles generated from the game's API.
- `std/`: the selene standard library definition, generated from the installed game.
- `templates/`: `selene.toml`, `stylua.toml` and a starting project config.

### Machine governor: tunable memory guards and one lock, on every OS

Several projects' labs, each with JVMs of several GiB, often share a machine with the user's own game. Without one shared lock and one set of memory guards, they can fill memory together and freeze the machine.

- **Tunable guards, in the user's own `machine.toml`:** in the user's config folder (`~/.config/stagehand/` on Linux; the platform's own config folder on macOS and Windows), never in a repository.
  - `start_above_gib` (default 14): a game session or heavy run starts only above this much available memory. Below it, the run waits in the queue or fails NOT RUN, as the user chooses (`on_low = "wait" | "fail"`).
  - `stop_below_gib` (default 8): below this, `stagehand` stops everything it started, gently. The client quits, the server is sent `quit`, then a term signal, then a kill after a grace period.
  - `kill_below_gib` (default 5): below this, `stagehand` kills everything it started at once.
  - `run_max_gib` (none by default): the most memory one run's whole process tree may use. It is enforced by the kernel where the platform allows (see below) and by the watchdog everywhere. Caps for each kind of run (a session, a JVM tool, a worker) can follow.
  - `poll_ms` (default 1000) and `grace_s` (default 20) under `[memory]`; `cores` (default `0,1`) and `nice` (default 19) under `[cpu]`; `heavy_slots` (default 1) and `extra` under `[locks]`; `enforce` (`auto` or `soft`).
  - Projects may make the guards stricter in their own config, never looser.
- **Read the same way everywhere:** available memory, and each started process's memory, are read through the `sysinfo` crate on Linux, macOS and Windows, with `MemAvailable` from `/proc/meminfo` used directly on Linux, where `sysinfo` reads it anyway.
- **Applied to every process the lab starts, as one unit:**
  - **Unix:** each session or tool is its own process group, so a stop reaches every child. On Linux, children also get `PR_SET_PDEATHSIG`.
  - **Linux with a systemd user manager** (Arch, Fedora, Ubuntu, Debian, openSUSE and most others): each unit is also a `systemd-run --user --scope` with `MemoryMax=` set a margin above the per-run cap (a tenth, at least half a GiB, so the watchdog stops the run gently first) and `MemorySwapMax=0`. CPUs are pinned with `sched_setaffinity`, which needs no delegated cpuset controller. This is "hard: systemd scope".
  - **Linux without systemd** (OpenRC, runit, s6, and containers): `stagehand` writes `memory.max` and `cpuset.cpus` itself where a delegated cgroup v2 subtree is writable ("hard: cgroup"). Otherwise it uses the watchdog ("soft").
  - **Windows:** each unit is a Job Object with a job memory limit, a CPU affinity and rate, and kill-on-job-close ("hard: job object").
  - **macOS:** each unit is a process group at background priority, with the watchdog ("soft").
  - Pinning and priority are system calls (`sched_setaffinity`, `setpriority`, the job's affinity), so no `taskset` or `nice` package is needed.
- **One machine-wide lock:** Rust's `File::lock` (`flock` on Unix, `LockFileEx` on Windows), released by the operating system when its holder dies, so a crash never leaves a stale lock. It provides slots for the JVM count and the cores. It lives in `$XDG_RUNTIME_DIR/stagehand` on Linux (falling back to a per-user directory under the temporary folder), `$TMPDIR` on macOS, and `%LOCALAPPDATA%\stagehand\run` on Windows.
  - `extra_locks` in `machine.toml` names other projects' lock files (for example another project's own `heavy.lock`), so that `stagehand` honours them and they honour `stagehand`.
  - `stagehand hold -- <command>` runs any command under the lock and the guards. Labs written in other languages can respect the shared limits on the first day, before anything is ported.
- **A guard stop is not a loss:** a run stopped by a guard is reported as `STOPPED (memory: 7.4 GB available, below 8)`, never as a failure. Judges and baselines never count it.
- **Never touched:** the user's own running game (`ProjectZomboid64`) and `~/Zomboid`, apart from reading the recorded terms acceptance. The guard counts the game's memory as the machine's, and only ever stops processes `stagehand` recorded starting. `stagehand` never accepts the game's terms.
- **Sessions on Windows:** the private display (Xvfb) and OS input (`xdotool`) are X11-only, and they also work under a Wayland desktop. Input moves into the game first: the fixture drives keys, clicks and UI through the game's own input and UI objects, so OS input becomes optional. On Windows, the client window goes on a hidden desktop (`CreateDesktop`). Linux sessions come first. Unit tests, the interpreters, lint, packaging and the governor work on Windows from the start.

### Sessions and the in-game command set

- **Session plumbing:** ZedWatch's session plumbing is generalised.
  - Any number of clients (`--clients N`), each with its own access level: admin, user, or none.
  - Mods to load, given as a list with a load order, including Workshop mods found in the Steam library (Lifestyle, NeatUI).
  - Sandbox and server options set from the scenario.
  - The map can be chosen. Seeds are fixed.
  - Save, quit, reconnect and continue-save are steps that a test can check.
- **Command channel:** ZedWatch's, renamed and kept.
  - Commands go into an atomic sequence-numbered file. Acknowledgements come back in the game's own console, and tailing survives log rotation.
  - Results are `key=value` fields that Rust parses into typed readings.
  - A mod adds verbs from its own small fixture mod (`Lab.register("zw", fn)`), so the shared fixtures never name a mod.
- **Commands:** grouped by what they act on. Server-authoritative ones go through the server fixture.
  - **World:** `time set|advance|speed`, `weather`, `sandbox <option> <value>`, `population on|off`, `power`, `water`, `save`, `wait-loaded` (chunks around a square), `terrain`, `find-clear <n>`.
  - **Survivor:** `tp` (waits for chunks), `stats` (hunger, thirst, fatigue, endurance, boredom, stress, panic, pain, wetness, temperature, calories, weight; set and read), `moodles`, `injure <part> <kind>` (every kind, including fractures, burns, infection and treatments, and the read-back of every part), `perk <name> <level|xp>`, `trait`, `heal`, `god`, `invisible`, `respawn`, `encumber`.
  - **Items:** `give` (server item IDs), `strip`, `equip`, `wear`, `container place|fill|read` (shelves, fridges, trunks, bags with weight reduction), `fluid <item> <type> <ml> [taint]`, `floor-item`.
  - **Objects:** `door`, `window`, `rope`, `alarm`, `tile <sprite>` (yoga mat, stove, bed, tap), `car spawn|fuel|seat|engine|enter`, `generator`, `safehouse <owner> <members>`, `corpse`.
  - **Zombies:** `spawn` (speed class, crawler, floor, toughness-correct health), `clear`, `aggro`.
  - **Actions:** `busy`, `act` (the game's own timed actions), `queue` (read, with types and owners), `wait-idle`.
  - **Input and UI:** `key`, `click <ui-element>` (found by name, title or type and clicked at its centre on screen), `menu` (read the open context menu), `ui` (window geometry), `font-size`, `screenshot` (from the private display).
  - **Escape hatches:** `lua <chunk>` and `run <file>`.
- **Traces:** a generic trace stream covers the survivor's state, nearby zombies, frame rate and garbage-collector pauses. Mods add their own trace lines through the same registry.

### Scenarios and judging

- **Two ways in:**
  - Rust (`impl Scenario`, `impl Judge`) for projects with their own lab binary, such as ZedWatch.
  - TOML scenario files for the Python projects, with steps (`setup`, `wait`, `do`, `expect`) over typed readings.
- **Runs:**
  - Rounds and seeds, rotation per round.
  - A lab error (the session failed) is told apart from a failure (the mod failed) and is retried.
  - `report.json` and `report.md` are written after every scenario. They use LuaBuddy's PASSED, FAILED and NOT RUN, with ZedWatch's per-outcome fields as each judge's own payload.
- **Simulations:** fighting, surviving and just being in the world come as two kinds of run.
  - **In the real game:** a quiet-world profile (no zombies) at accelerated time, judged over in-game hours. Examples are SecondNature keeping a survivor fed and rested for three days, LootBox finishing long hauls, and KnoxAtlas driving a route on its fuel. Fighting is ZedWatch's scenarios.
  - **Hermetic:** a generic harness that each mod plugs its own world into. It provides seeded rounds, variants, fingerprints, the baseline ratchet, the hunt, workers, the search (tune), calibration and conformance plumbing, and replay of in-game snapshots. It ships no world model of its own: ZedWatch's `Sim` stays ZedWatch's. A shared needs-and-time model could follow once a second mod needs one (an open choice).

### Static checks, lint and format

- **Lint and format:** `stagehand lint` runs selene and `stagehand fmt` runs StyLua. Both are Rust libraries (`selene-lib`, `stylua`), linked in, so a mod needs nothing else installed. Both use `full_moon`, the interpreter's parser.
- **Generated standard library:** `stagehand std` generates selene's standard library definition from the installed game. It reads the exposed Java classes and global functions from the jar's class files with LuaBuddy's Rust class-file reader (no JVM needed, which keeps the one-JVM slot free), and the game's own Lua globals from `media/lua`. Selene then knows exactly what Kahlua and the game define.
- **Shared gates, which each mod switches on in its config:**
  - Kahlua traps (KnoxAtlas's rules).
  - Every global read must be defined (ZedWatch's gate).
  - `require` resolution, ASCII-only source and the package allowlist (LootBox).
  - "Client code calls no world-mutating method" (KnoxAtlas's `worldcalls`, generated from the jar).
  - Source fingerprint before and after a run.
- **Game doubles:** generated from the same API, so a double that calls a method the game lacks raises an error. This is the LootBox tooltip bug, prevented.
- **Lua from the install or another mod:** the game's own `media/lua`, or another mod's Lua, can be loaded into unit runs in either interpreter. That covers SecondNature's stock replays and LootBox's NeatUI, without a pinned copy in each repository.

### Facts, packaging, release

- **Facts:** class-file constant reads and method fingerprints are done in Rust (LuaBuddy's `classfile.rs`). AnimSet, item-script and translation readers stay in `facts`. The `--check` and `--accept-engine` protocol is shared, and so is a fingerprints file with a note on each entry. ZedWatch's `FactsProbe` stays only for values that need the game's code to run.
- **Packaging:** ZedWatch's allowlist builder, LootBox's and SecondNature's deterministic zip and manifest, KnoxAtlas's `git archive` source, LuaBuddy's reproducible double build, preview PNG validation, and tag and version agreement. This replaces each project's Python `build.py`.
- **Downgrade tests:** KnoxAtlas's older-releases-over-new-data check becomes a generic `stagehand downgrade` later, once a second mod wants it.
- **Publishing:** stays with SteamWorkshopPublisher, outside `stagehand`.

### Adoption

- **Mods with their own Rust lab:** these depend on `stagehand` crates by git tag and keep a thin binary for their own commands. ZedWatch's `zw-lab` keeps `arena`, `facts` choices, `calibrate`, `tune` and `replay` on the shared plumbing. LuaBuddy's `xtask` can take the verifier core and discovery from `stagehand`, which in turn takes its class-file reader and report format.
- **Other mods:** these use the CLI and a `stagehand.toml` that lists the mod IDs, source paths, allowlist, test globs, extension fixtures, scenario files, and extra mods to load.
- **Order:**
  1. The governor and `hold` go into every project's existing lab first, because they are cheap and protect the machine.
  2. ZedWatch moves next, as the origin. Its scenarios, units and arena must give the same results on `stagehand` as on its own lab.
  3. KnoxAtlas, LootBox and SecondNature move their unit runs, Kahlua runs and packaging, then their live labs.
  4. LuaBuddy shares code in both directions.
- **Order of building, once approved:** each step lands as small merged changes with its own checks.
  1. Skeleton, governor, `hold`, discovery and verifier core.
  2. Sessions, fixtures with the registry, `send`, `stop`, and scenarios in Rust and TOML.
  3. The Kahlua runner, unit runs, generated doubles and std, `lint`, `fmt` and packaging.
  4. The hermetic harness on the runtime repository's `Runtime` interface. The interface, profile, parity check and bake-off are built in that repository, in parallel.
  5. The facts, calibrate, tune and replay plumbing, and ZedWatch's adoption.

## Open choices

1. The name: `stagehand`.
2. The interpreter: to be chosen by the bake-off (see "The interpreter").
3. Machine limits: locks plus kernel scopes on many distributions and Windows, and tunable, OS-independent memory guards (see "Machine governor"). The defaults are still to be confirmed.
4. The scenario format for the Python projects: TOML (recommended), or Lua scenario scripts run by the fixture.
5. Hosting: public or private, under MIT like the mods.

