# stagehand

stagehand is a shared, Rust-first lab for Project Zomboid (Build 42) mods. [docs/design.md](docs/design.md) is the design it is built to. Build toward it in small changes that each pass their checks.

## Keep the design

- Rust everywhere outside the game. In-game fixtures are Lua, because the game runs only Lua.
- Nothing here is any one mod's. A mod's own scenarios, judges, facts and fixture verbs live in that mod and plug in through stagehand's interfaces.
- The machine is its user's. Every process stagehand starts goes through `machine::guard`: its CPUs and priority, its memory cap, and the watchdog. Every heavy run also goes through `machine::start_heavy`, which takes the lock and checks the memory gate. The limits come only from the user's `machine.toml`, or, where it leaves a key out, from shares of the machine's own memory and CPUs (`machine::config`); never hard-code a machine's limit (memory to keep free, CPUs, times of day) anywhere else, and never assume one machine, operating system or desktop.
- Never touch the user's running game or `~/Zomboid`, apart from reading the recorded terms acceptance. Never accept the game's terms. Stop only processes stagehand started itself.
- `sim` and `unit` share what they know of kahlua-rs in `crates/stagehand/src/lua.rs` (environments, the install, the guarded child and its line protocol); keep it there rather than in either. A unit run gives a file nothing the game's Kahlua lacks beyond Lua 5.1's `package`, `ARGS` and `clock`, and, when the project asks, `stagehand/doubles`, whose every class, method and global comes from the game's own API (`crate::game_api`, read from the jar and the runtime the game ships): never write one of the game's names into stagehand by hand.
- `facts` reads the game's classes through `crate::game_api`'s reader, as the doubles do, and runs no JVM. A fingerprint must hold across a rebuild of the same code and change with any change to what it does: render every constant by what it is (a call site by its bootstrap's content, a lambda by its body), and keep line numbers, local names and the constant pool's layout out of it. Watched code not as recorded is never written past without `--accept-engine`. Its readers of the game's data files (`facts/files.rs` and `facts/files/`) follow the game code that loads each format and its post-load passes (`PZXmlUtil` and the JAXB binding of each node for XML; the script manager, its buckets and each object's loader and lifecycle for scripts; `Translator` and its accessors for translations; Kahlua's number conversion for every value), and watch that code: read it before changing how a file is read, and refuse what it does not settle rather than guess.
- `calibrate` measures only from recorded runs and binds its module to their exact bytes; a measured value is never fitted to the model. What a run's readings are and what the model predicts stay the mod's (`calibrate::Run::measure`, `calibrate::compare`); stagehand gives the event-field reader and the judgment against other runs as defaults. A verdict against other runs says how likely chance alone would give it, and one judgment's rows share `calibrate::LEVEL`: never call a run outside by a margin picked by eye. Every measurement declares its sampling unit (in `stagehand.toml` and in Rust calls), and nothing assumes readings independent unless declared. Resampling seeds come from the test and its sizes, never from which reading sits in which run, so a judgment repeats; statistical work stays bounded; the full list of set-aside readings stays out of anything that ships.
- `tune` moves only the literals of the one file a mod opts in (`-- stagehand tune`), never the facts module, the fingerprints, the calibration module or the baseline. A candidate reaches the model only as that file, through `require`, so the mod's own code reads it as it reads the shipped one; a gain counts only on seeded rounds held out from training, beyond chance (`calibrate::LEVEL`; each held-out round is one unit, and where a round's gain is bounded the test assumes no symmetry), and when the record the baseline holds loses nothing scenario by scenario. Aliases of the tuned file are refused, and trials never load from `.lab` or `.git` under a root.
- `replay` gives the mod's `replay(state, span_ms, round)` only a moment's recorded state and span, never what the game did of it; a verdict says kinder or harsher only where every round of the model fell on one side of the game's value beyond the metric's tolerance, and a window that cannot be judged is set aside with its reason rather than failing the rest.
- A simulation's driver (`crates/stagehand/src/sim/driver.lua`) uses only what both kahlua-rs's pool and the game's own Kahlua runner give a script (`ARGS`, `require`, `claim`, `clock`, `print`), so the game's Kahlua can play the same rounds. kahlua-rs is a dependency pinned by revision; its changes are made in its own repository.
- What the game's Lua cannot reach in a lab game (its frame clock, its display) is fitted by the lab-only Java agent in `agent/` (`agent/README.md`), loaded with `-javaagent` into disposable lab games only, never shipped and never put into the user's game. It builds with the JDK alone (the class-file API and reflection, none of the game's classes at build time); every change it makes is checked first against the code it expects, and code that is not as expected is left as the game has it, said on the console. `agent/classes` is its build, embedded as is: rebuild it after changing `agent/src` (below), and CI fails when the two differ.
- Use the platform's own mechanisms, behind `cfg`: systemd scopes, cgroups, process groups and signals on Unix, job objects on Windows. Never depend on a distribution's packages where a system call does the job.

## Verify

Build the whole change first, then test from the outside in. Start with the `stagehand` command as users and scripts run it (`crates/stagehand-cli/tests`), then the library against real processes (`crates/stagehand/tests`), then units. Take every expected value from the request, a measurement or a hand calculation, never from the code.

```sh
taskset -c 0,1 cargo fmt --all --check
taskset -c 0,1 cargo clippy -j 2 --all-targets -- -D warnings
taskset -c 0,1 cargo test -j 2 -- --test-threads 2
cargo check --all-targets --target x86_64-pc-windows-gnu
cargo check --all-targets --target x86_64-apple-darwin
```

After changing the agent's source, rebuild what is embedded with JDK 27:

```sh
rm -rf agent/classes && javac --release 25 -Xlint:all -Werror -d agent/classes $(find agent/src -name '*.java' | sort)
```

Build and test on a few CPUs at low priority, one JVM at a time, and start a game session only when `stagehand status` says a heavy run could start. The tests rehearse memory through `$STAGEHAND_AVAILABLE_FILE`, the clock through `$STAGEHAND_CLOCK_FILE`, the machine's time zone through `$STAGEHAND_ZONE_FILE` and the machine through `$STAGEHAND_MACHINE_GIB` and `$STAGEHAND_MACHINE_CPUS` rather than reading or pressing on the real ones; expected values come from those stand-ins, worked out by hand.

## Write

Write Markdown prose as one logical line per paragraph.

## Commit

Commit messages follow [Conventional Commits](https://www.conventionalcommits.org/): `type(scope): summary` in the imperative, at most 100 characters. Scopes name the module or area: `machine`, `guard`, `lock`, `game`, `verify`, `session`, `agent`, `fixture`, `scenario`, `kahlua`, `check`, `package`, `facts`, `calibrate`, `tune`, `replay`, `harness`, `cli`, `docs`, `ci`.
