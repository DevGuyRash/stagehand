# stagehand: design

This is the design stagehand is built to. It came out of a survey of how several Project Zomboid mods test themselves, and what they repeat. Every one of them had rebuilt the same pieces: install discovery, the game's own JVM with a disposable cache, a private display, a loopback server, a fixture mod that reads commands from a file, and a runner for the game's Kahlua interpreter. They all needed more control over the world than any one of them had: stats, injuries, skills, items and containers, vehicles, time and weather, several clients, UI by element, and long runs in a quiet world. None had a shared guard for the machine they all run on.

## Scope

stagehand is for any simulation a Project Zomboid mod needs, and for no mod in particular. In the real game, that means scenarios of any kind:
- fights;
- survival needs over days;
- building, farming and cooking;
- looting and containers;
- vehicles and routes;
- many clients with different permissions;
- UI;
- saves, reloads and downgrades;
- work at the scale of the whole map.

Outside the game, hermetic simulations of a mod's own world run in the Kahlua port, with seeded rounds, variants, fingerprints, ratchets, adversarial search, tuning, calibration from in-game traces, and replays of in-game moments. A mod plugs in its own scenarios, judges, fixture verbs, world models and facts; nothing in stagehand names or assumes any one mod.

## Design

### The interpreter: a Rust port of Kahlua2

The fast Lua runtime is a Rust port of upstream Kahlua2 (krka/kahlua2, MIT), the interpreter the game embeds, in a repository of its own. It is a port, not an imitation: Kahlua2's own compiler, VM and libraries, ported, and checked against Kahlua2's own Lua test suite.

- **The game's changes are a separate crate.** The game's Kahlua differs from upstream: its tables are built on a Java `Map`, `next` is gone, and there are other changes. Those changes are not MIT and are not copied. A separate Project Zomboid crate reproduces them from the game's observed behaviour, checked against the game's real Kahlua.
- **Parity check:** every hermetic round's fingerprint (a mod's own, the script's own) is compared with the game's real Kahlua running the same rounds. The check names the first scenario that differs.
- **The known gap:** the game's math library calls `java.lang.Math`. On x86, `sin`, `exp` and `pow` are JIT intrinsics there and cannot be matched bit for bit without porting GPL code. `atan2` can be matched. The parity report says which scenarios differ, and why where it can tell. Mods keep their own Lua robust to last-bit differences.
- **No C, so threads:** one interpreter per worker thread, with panics caught per worker. Stopping a run, an instruction budget, a memory count per interpreter and a call-depth limit (a Lua error, never a Rust stack overflow) let the guard reach workers.
- **LuaJIT** is kept only as a one-off speed reference, run through its own command, never embedded.
- **The game's Kahlua stays the judge** and the measure of in-game cost. Its runner (the game's JVM with a small Java host) is the runtime repository's too, handed to stagehand as a ready command that stagehand runs under its own guard and lock.

What stagehand needs of the runtime's API:
- `print` and error output delivered for each worker.
- `interrupt()`, budgets and a memory cap.
- Structured errors in Kahlua's own wording.
- `check_syntax` and the globals each chunk reads and writes, for lint and packaging.
- Globals, tables, functions and class-keyed objects from Rust, for generated game doubles that cannot invent the game's API.
- Ordered `require` roots, including the installed game's own `media/lua`.
- Injectable `ZombRand`, `clock` and `getTimestampMs`.
- A worker pool sharing only `claim(name)`.
- A Kahlua2 profile and a Project Zomboid profile.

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
- The Lua runtime is not in this workspace: the Kahlua2 port, its Project Zomboid crate, the game's Kahlua runner and the parity check are a repository of their own (its name is still to be chosen). `stagehand` depends on it by git tag.
- `crates/cli`, the one binary.
- `fixtures/`: the generic client and server fixture mods, written in Lua because the game runs only Lua.
- `lua/`: the test helpers, plus game doubles generated from the game's API.
- `std/`: the selene standard library definition, generated from the installed game.
- `templates/`: `selene.toml`, `stylua.toml` and a starting project config.

### Machine governor: tunable memory guards and one lock, on every OS

Several projects' labs, each with JVMs of several GiB, often share a machine with the user's own game. Without one shared lock and one set of memory guards, they can fill memory together and freeze the machine.

- **Tunable guards, in the user's own `machine.toml`:** in the user's config folder (`~/.config/stagehand/` on Linux; the platform's own config folder on macOS and Windows), never in a repository. Many modders run stagehand on machines of every size and on every desktop OS, so no default is any one machine's: each is a share of the machine's own memory or CPUs, read through `sysinfo`, and the file overrides any of them.
  - `start_above_gib` (default a quarter of the machine's memory, to a tenth of a GiB): a game session or heavy run starts only above this much available memory. Below it, the run waits in the queue or fails NOT RUN, as the user chooses (`on_low = "wait" | "fail"`).
  - `stop_below_gib` (default an eighth): below this, `stagehand` stops everything it started, gently. The client quits, the server is sent `quit`, then a term signal, then a kill after a grace period.
  - `kill_below_gib` (default a twelfth): below this, `stagehand` kills everything it started at once.
  - `run_max_gib` (none by default): the most memory one run's whole process tree may use. It is enforced by the kernel where the platform allows (see below) and by the watchdog everywhere. Caps for each kind of run (a session, a JVM tool, a worker) can follow.
  - `poll_ms` (default 1000) and `grace_s` (default 20) under `[memory]`; `cores` (default `quarter`: a quarter of the machine's CPUs, never fewer than two; also `all`, `half`, a count or a list such as `0,1`) and `nice` (default 19) under `[cpu]`; `heavy_slots` (default 1) and `idle_s` (default 1800) under `[locks]`; `enforce` (`auto` or `soft`).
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
  - One lock system: other tools share the machine by running under `stagehand hold`, never by lock files of their own, and every stagehand on a machine speaks the same protocol (an upgrade stops the older ones).
  - `stagehand hold -- <command>` runs any command under the lock and the guards. Labs written in other languages can respect the shared limits on the first day, before anything is ported.
- **A schedule:** `[[schedule]]` windows (`from` and `to` as `HH:MM` in the machine's own local time, `/etc/localtime` on Unix whatever a run's `TZ`, read through `jiff`; a window may cross midnight, none may overlap) each set any of `heavy_slots` and the memory and CPU keys while they last: more runs at once, more CPUs and lower floors at night, say, when the machine is otherwise idle. A run is admitted under a short admission lock, counting every slot held (a run that outlives the window that opened its slot still counts), and keeps the CPUs, priority, cap and grace of the minute it was admitted (a CPU affinity and a held lock are not taken back halfway); its memory floors follow the clock, since they protect whatever else the machine is doing now, with a gentle stop before a kill line raised by a closing window counts. Shares and counts of CPUs are taken from the highest-numbered of those the process may use. A time zone that cannot be read applies no window.
- **A line, in turn by project:** every heavy run holds a ticket (a lock file it keeps locked, so a dead waiter leaves the line by itself) in the lock folder's `queue`, and is let in by one step under the admission lock: a free slot goes to the first run in turn that could start now (its project not paused, memory above its gate, still trying). A project's turn is the later of its last turn and when it began waiting, on one ordinal only admission moves; a project's own runs go in arrival order. Projects are named by git's common directory. A paused project (`stagehand pause`) keeps its place but is passed over. A game session with no request for `locks.idle_s` while every slot is held and the next fresh waiter in turn is another project's gives up its slot, stopped gently, after answering any request that came meanwhile.
- **Profiles:** `[profiles.<name>]` in the user's `machine.toml` holds a kind of run to its own lines (a long simulation that must run while other labs hold memory, say), chosen with `hold --profile <name>`. Only the user's file can loosen the machine's limits, and only for the runs it names. A profile is laid over the window of the time.
- **A governor only its callers obey frees no memory while other labs run outside it.** `hold` grows in worth as each lab adopts it; until a lab is ported, its existing command run through `hold` brings it under the same limits.
- **A guard stop is not a loss:** a run stopped by a guard is reported as `STOPPED (memory: 7.4 GB available, below 8)`, never as a failure. Judges and baselines never count it.
- **Never touched:** the user's own running game (`ProjectZomboid64`) and `~/Zomboid`, apart from reading the recorded terms acceptance. The guard counts the game's memory as the machine's, and only ever stops processes `stagehand` recorded starting. `stagehand` never accepts the game's terms.
- **Sessions on Windows:** the private display (Xvfb) and OS input (`xdotool`) are X11-only, and they also work under a Wayland desktop. Input moves into the game first: the fixture drives keys, clicks and UI through the game's own input and UI objects, so OS input becomes optional. On Windows, the client window goes on a hidden desktop (`CreateDesktop`). Linux sessions come first. Unit tests, the interpreters, lint, packaging and the governor work on Windows from the start.

### Sessions and the in-game command set

- **Session plumbing:**
  - Any number of clients (`--clients N`), each with its own access level (admin, user, or another role the server knows). A roster (`[session] clients` in the project or a scenario, or `--client ROLE[:USERNAME]`) gives each its account name and role, the server keeping a console admin of its own (built).
  - Mods to load, given as a list with a load order, including Workshop mods found in the Steam library (Lifestyle, NeatUI).
  - Sandbox and server options set from the scenario.
  - The map can be chosen. Seeds are fixed.
  - Save, quit, reconnect and continue-save are steps that a test can check.
- **Command channel:**
  - Commands go into an atomic sequence-numbered file. Acknowledgements come back in the game's own console, and tailing survives log rotation.
  - Results are `key=value` fields that Rust parses into typed readings.
  - A mod adds verbs from its own small fixture mod (`Stagehand.register("zw", fn)`), so the shared fixtures never name a mod.
- **Commands:** grouped by what they act on. Server-authoritative ones go through the server fixture.
  - **World:** `time set|advance|speed`, `weather`, `sandbox <option> <value>`, `population on|off`, `power`, `water`, `save`, `wait-loaded` (chunks around a square), `terrain`, `find-clear <n>`.
  - **Survivor:** `tp` (waits for chunks), `stats` (hunger, thirst, fatigue, endurance, boredom, stress, panic, pain, wetness, temperature, calories, weight; set and read), `moodles`, `injure <part> <kind>` (every kind, including fractures, burns, infection and treatments, and the read-back of every part), `perk <name> <level|xp>`, `trait`, `heal`, `god`, `invisible`, `respawn`, `encumber`.
  - **Items:** `give` (server item IDs), `strip`, `equip`, `wear`, `container place|fill|read` (shelves, fridges, trunks, bags with weight reduction), `fluid <item> <type> <ml> [taint]`, `floor-item`.
  - **Objects:** `door`, `window`, `rope`, `alarm`, `tile <sprite>` (yoga mat, stove, bed, tap), `car spawn|fuel|seat|engine|enter`, `generator`, `safehouse <owner> <members>`, `corpse`.
  - **Zombies:** `spawn` (speed class, crawler, floor, toughness-correct health), `clear`, `aggro`.
  - **Actions:** `busy`, `act` (the game's own timed actions), `queue` (read, with types and owners), `wait-idle`.
  - **Input and UI (planned, [#27](https://github.com/DevGuyRash/stagehand/issues/27)):** `key`, `click <ui-element>` (found by name, title or type and clicked at its centre on screen), `menu` (read the open context menu), `ui` (window geometry) and `font-size`. Opt-in snapshots of the lab’s own Xvfb framebuffer are available through the standing session owner (see the [README](../README.md#game-sessions)); they do not drive input.
  - **Escape hatches:** `lua <chunk>` and `run <file>`.
- **Traces:** a generic trace stream covers the survivor's state, nearby zombies, frame rate and garbage-collector pauses. Mods add their own trace lines through the same registry.

### Driving the game itself (lab sessions only)

A lab session is disposable and the lab's alone, so stagehand may bend the game in it as far as the game allows. It never does so in the user's own game.

- **World speed, two kinds:**
  - **Clock speed:** the game's own time multiplier and day length. Needs, the clock, growth and decay advance faster per tick. It is cheap, but each tick's step grows, so it suits needs, time of day, farming and decay, not fights or movement.
  - **Tick speed:** the engine's own loop runs faster than real time, with every tick the same size. Behaviour stays the same, only sooner. It is bounded by the CPU, and turning rendering off is what frees it. Built for single-player sessions (`--tick`): the lab's agent gives the game's frame timing a clock that advances one 1/60 s step a frame and paces it to the rate asked for. The game's workers (paths, lighting, chunk streaming, regions) keep in step with the tick: their sleeps are game time and every cycle runs between two frames, so behaviour stays the same at any speed.
  - **Ownership:** in multiplayer the server owns the clock, and clients follow it.
  - **Recording:** every run records the speed it achieved (in-game seconds per real second) and its tick step. A scenario declares the speeds it tolerates, so a fight is never judged at a clock speed that changes it.
  - **Mechanisms:** they are read from the game's code before they are used: the time multiplier, the server's time settings, the frame limiter, the server loop's sleep. Where the engine has no switch, a lab-only Java agent (the kind of JVM patching an in-game mod manager does) may lift a limiter inside disposable sessions only. It is never shipped and never touches the user's game.
- **Rendering below the minimum:**
  - The cheapest options the game has: the smallest textures, no blood, puddles, reflections or shadows, and the UI drawn rarely; with no display, compressed textures too (software OpenGL keeps them in the machine's memory: 6.9 GB became 4.4 GB).
  - Then past what the options screen allows: a smaller window, a lower frame cap, the engine's own debug render switches (the `DebugOptions` groups for models, terrain tiles, weather, sprites, characters and the offscreen buffer), and software GL on the lab's own cores.
  - At the extreme, no world drawn at all, for runs that only simulate.
  - No display at all (built, `--no-display`): GLFW's null platform with software OpenGL, through the lab's agent, so a client needs no X server or input tool. The game's OpenGL calls that only write pixels (clears, draws, copies between framebuffers) are dropped there, since software OpenGL pays for them pixel by pixel and nobody sees a pixel. Every draw command of the game's own still runs, because some of them also keep the game's books: the world's draw commands hand chunk framebuffers back to the pool, and skipping them would leak.
  - **Fidelity:** each switch must change only what is drawn. A fidelity check plays the same rounds with and without it and compares fingerprints of the world's state (positions, health, inventories, the clock).
- **Exposure:** every lever is a fixture command (`speed`, `render`) and a scenario setting, with its effect measured and logged.

### Logging

Every session writes one structured event log, `events.jsonl`, beside the processes' own logs.

- **Line format:** one JSON object per line, with the wall time, the game's clock, the source (lab, server, client N, fixture, mod) and a kind.
- **What it records:**
  - every command sent and its acknowledgement, with sequence number and round trip; a console rotation can also record a copy recovered from process output (`rescued: true`), not a second acknowledgement of the command;
  - every guard and lock decision;
  - frame rate, tick rate and garbage-collection pauses, sampled;
  - the world speed and render settings in force;
  - the traces mods register (an entity's state changes, an action's start and end);
  - errors and Lua stack traces, with the file and line.
- **Raw logs kept whole:** the game restarts its console every few megabytes, so stagehand tails each console and keeps it entire.
- **Querying:** `stagehand log <evidence>` filters by kind, source, entity and time span, follows a live session, and prints a run's timeline. `report.md` summarises the run and links each failure to its span of the log.
- **Levels:** levels and per-source verbosity are scenario settings.

### Scenarios and judging

- **Two ways in:**
  - Rust (`impl Scenario`, `impl Judge`) for projects with their own lab binary.
  - TOML scenario files for projects without Rust code of their own, with steps (`setup`, `wait`, `do`, `expect`) over typed readings.
- **Runs:**
  - Rounds and seeds, rotation per round.
  - A lab error (the session failed) is told apart from a failure (the mod failed) and is retried.
  - `report.json` and `report.md` are written after every scenario. They use PASSED, FAILED, NOT RUN and STOPPED, with each judge's own fields as its payload.
- **Simulations:** fighting, surviving and just being in the world come as two kinds of run.
  - **In the real game:** a quiet-world profile (no zombies) at accelerated time, judged over in-game hours. For example: a survivor kept fed and rested for days, long hauls of items, a route driven on its fuel, crops grown through a season. Fights are scenarios like any other.
  - **Hermetic:** a generic harness that each mod plugs its own world into. It provides seeded rounds, variants, fingerprints, the baseline ratchet, the hunt, workers, the search (tune), calibration and conformance plumbing, and replay of in-game snapshots. It ships no world model of its own: a mod's model of its world stays the mod's. A shared needs-and-time model could follow once a second mod needs one (an open choice).
    - A mod gives a module of scenarios and `play(scenario, round, settings)`. stagehand's driver, a Lua chunk every worker runs, plays the rounds each worker claims, reseeds `ZombRand` (a pure-Lua `java.util.Random`) for every round, and prints one line per round. The driver uses only what the game's own Kahlua runner gives a script too (`ARGS`, `require`, `claim`, `clock`, `print`), so the same rounds can be played in the game's Kahlua for the parity check.
    - The workers run in a child process (`stagehand sim-worker`) under the machine's guard, so the run's cores, priority, memory cap and deadline are held like any other run's.

### Static checks, lint and format

- **Lint and format:** `stagehand lint` runs selene and `stagehand fmt` runs StyLua. Both are Rust libraries (`selene-lib`, `stylua`), linked in, so a mod needs nothing else installed. Both use `full_moon`, the interpreter's parser.
- **Generated standard library:** `stagehand std` generates selene's standard library definition from the installed game. It reads the exposed Java classes and global functions from the jar's class files with a Rust class-file reader (no JVM needed, which keeps the one-JVM slot free), and the game's own Lua globals from `media/lua`. Selene then knows exactly what Kahlua and the game define.
- **Shared gates, which each mod switches on in its config:**
  - Kahlua traps.
  - Every global read must be defined.
  - `require` resolution, ASCII-only source and the package allowlist.
  - "Client code calls no world-mutating method", the list generated from the jar.
  - Source fingerprint before and after a run.
- **Game doubles:** generated from the same API, so a double that calls a method the game lacks raises an error. Doubles written by hand have hidden real exceptions this way.
- **Lua from the install or another mod:** the game's own `media/lua`, or another mod's Lua, can be loaded into unit runs in either interpreter. That covers replaying the game's own code and loading other mods, without a pinned copy in each repository.

### Facts, packaging, release

- **Facts:** class-file constant reads and method fingerprints are done in Rust (a class-file reader, no JVM). AnimSet, item-script and translation readers stay in `facts`. The `--check` and `--accept-engine` protocol is shared, and so is a fingerprints file with a note on each entry. A small probe in the game's JVM is kept only for values that need the game's code to run.
- **Packaging:** an allowlist of what a mod may ship, a deterministic zip with a manifest of hashes, building from the committed tree (`git archive`), a reproducible double build, preview PNG validation, and tag and version agreement.
- **Downgrade tests:** older releases played over the data a newer one wrote (`stagehand downgrade`), later.
- **Publishing:** stays outside `stagehand`.

### Adoption

- **Mods with their own Rust lab:** these depend on `stagehand` crates by git tag and keep a thin binary for their own commands (their own scenarios, judges, facts, tuning and replays) on the shared plumbing.
- **Other mods:** these use the CLI and a `stagehand.toml` that lists the mod IDs, source paths, allowlist, test globs, extension fixtures, scenario files, and extra mods to load.
- **Order:**
  1. `hold` goes into each existing lab first, because it is cheap and protects the machine.
  2. The lab stagehand grew out of moves next, and must give the same results on `stagehand` as on its own lab.
  3. Other mods move their unit runs, Kahlua runs and packaging, then their live labs.
- **Order of building, once approved:** each step lands as small merged changes with its own checks.
  1. Skeleton, governor, `hold`, discovery and verifier core.
  2. Sessions, fixtures with the registry, `send`, `stop`, and scenarios in Rust and TOML.
  3. The Kahlua runner, unit runs, generated doubles and std, `lint`, `fmt` and packaging (built: `stagehand unit` runs a mod's test files in kahlua-rs, each in a fresh state with Lua 5.1's `package` and `require`, and with `doubles = true` gives them `stagehand/doubles`, game doubles generated from the API in the game's jar and its Java runtime: the classes, members and refusals of Kahlua's own exposer, read from its code).
  4. The hermetic harness on the runtime repository's interpreter (`stagehand sim`, built: rounds, seeds, workers, fingerprints, the ratchet, the hunt and comparison between runs). The port and its parity check are built in that repository, in parallel.
  5. The facts, calibrate, tune and replay plumbing (built: `stagehand facts`, its class-file reads and fingerprints, which stop at watched code not as recorded until it is accepted, and its AnimSet, item-script and translation readers, each by the rules of the game code that loads the file and watching that code; a value that depends on the sandbox, the world or an instance is refused rather than guessed; and `stagehand calibrate` and `conform`, measured values from the fields fixtures write into session event logs, held to those runs by their digests, and each kind judged against runs the model was not made from, by a chance whose sampling unit (a whole session, or an independent reading) each measurement declares, repeatable on the same inputs and with its work bounded; and `stagehand tune`, a seeded search of the constants a mod declares tunable, played through its own simulation, and written only when held-out rounds show the gain beyond chance (each round one paired gain; a test free of symmetry wherever a gain is bounded) and the record the baseline holds loses nothing; and `stagehand replay`, each moment a fixture recorded in a session played again in the mod's simulation from its state over its span, and what came of it set beside what the game did).

## Open choices

1. The name: `stagehand`.
2. The interpreter: a Rust port of Kahlua2 with a Project Zomboid crate (see "The interpreter"); its repository's name is still to be chosen.
3. Machine limits: locks plus kernel scopes on many distributions and Windows, and tunable, OS-independent memory guards (see "Machine governor"). The defaults are shares of each machine's memory and CPUs, and the user's file may set any limit and give times of day their own (decided).
4. The scenario format for the Python projects: TOML (recommended), or Lua scenario scripts run by the fixture.
5. Hosting: public or private, under MIT like the mods.

