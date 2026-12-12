# stagehand

stagehand is a shared, Rust-first lab for Project Zomboid (Build 42) mods. It stages the scenes a mod is tested in: the game's own dedicated server with optional clients, fixtures that set up the world, scenarios and their judges, the game's own Kahlua interpreter for unit runs, and the packaging that ships. It keeps every project's lab to the same limits on the machine they share. In-game fixtures stay Lua, because the game runs only Lua; everything around them is Rust.

The design is in [docs/design.md](docs/design.md). Built so far: the machine governor, game discovery, the verifier core, game sessions with the lab's fixture, scenarios, world speed, render levels and the event log. Lint, format and packaging work. Unit runs and hermetic simulations run on [kahlua-rs](https://github.com/DevGuyRash/kahlua-rs), the Rust port of the game's Kahlua: a mod's test files each in a fresh state, and its simulation in seeded rounds on worker threads, with the ratchet, the hunt and fingerprints compared between runs. Game facts are read from the game's own classes, with the engine code a mod relies on fingerprinted. Calibration measures what only play shows from recorded sessions, and conformance says where new sessions fall outside those measurements. Tuning searches the constants a mod declares tunable in its own simulation, and replay plays a session's recorded moments again in it, beside what the game did.

## Install

For a real-game walkthrough, see [Running a mod in Build 42](docs/native-lab.md). It includes a small independent mod, a wall-clock control, timed scenarios, resource measurements and the limits of each comparison. Clients run with `-nosound`, which can interrupt a mod that calls a sound method missing from the game's dummy emitter.

From a checkout:

```sh
cargo install --path crates/stagehand-cli
```

That puts `stagehand` in `~/.cargo/bin`.

## Commands

- `stagehand hold -- <command> [args...]` runs a command under the machine's limits. A heavy run (a game session or a JVM tool) first takes a heavy slot of the machine-wide lock, in turn, and starts only once enough memory is available. `--light` skips the slot and the start gate, which suits a build. Every run is kept to the configured CPUs at the configured priority and watched by the memory guards. `--profile <name>` holds the run to a named profile of the machine's configuration instead of its own limits. `--no-wait`, `--wait-max <s>` and `--deadline <s>` bound the wait and the run, and `--needs-gib <GiB>` says how much the run will take as it gets going. A heavy run that has to wait takes its place in line (see [Waiting in line](#waiting-in-line)).
- `stagehand status [--profile <name>]` shows the limits (as a profile sets them, if one is named), the profiles there are, the memory available now, whether a heavy run could start, how firmly limits can be held on this machine, who holds the lock, the line of runs waiting and the projects paused.
- `stagehand pause [--project <dir>]` and `stagehand resume [--project <dir>]` pause and resume a project's heavy runs (by default the current folder's project): while paused, its waiting runs keep their place in line but let every other project go first, and its new ones wait; its running runs go on.
- `stagehand game [--game <dir>]` finds the installed game: in `--game`, else in `$PZ_GAME_DIR`, else in the Steam libraries that `libraryfolders.vdf` lists.

### Lint, format and package

- `stagehand lint [--root <project>] [paths]` lints a mod's Lua with selene, linked in, under the project's `selene.toml`. It reads only Lua 5.1, so `goto`, LuaJIT's literals and later Lua's syntax are errors, as they are in the game. `std = "lua51+pz"` adds a library of the project's own, `pz.yml` in selene's format, beside `selene.toml`. It exits 1 on any error.
- `stagehand std [--root <project>] [--game <dir>]` generates selene's library for the game from the installed game, reading its class files with no JVM. It covers the classes the game exposes to Lua, its global functions, the globals its Java sets and its own Lua defines, and the globals the mod's files share. It marks `next` as removed, since the game's Kahlua has none. The result is `pz.yml`, used as `std = "lua51+pz"`.
- `stagehand fmt [--root <project>] [--check] [paths]` formats with StyLua, linked in, under the project's `stylua.toml`, reading Lua 5.1. With `--check` it changes nothing and exits 1 if any file is not formatted.
- `stagehand package [--root <project>]` builds the mod's Workshop package from `stagehand.toml`. It holds only what `[package] allow` names (folders written as `**`), checks the Lua is ASCII if `ascii_lua` is set, and writes `<id>-<version>.zip` with fixed times and order plus `manifest.json` with every file's SHA-256. The same tree gives the same bytes.

With no paths, `lint` and `fmt` check every Lua file under the mod folder that `stagehand.toml` names:

```toml
[mod]
source = "Contents/mods/MyMod"   # the folder with 42/mod.info

[package]
allow = ["mod.info", "*/mod.info", "**/*.png", "common/media/lua/**/*.lua"]
extra = ["LICENSE"]
ascii_lua = true
out = "dist"
```

### Unit runs

`stagehand unit` runs a mod's own test files in kahlua-rs, in the game's Kahlua environment (`pz`, which needs only the install's own `stdlib.lua`) or upstream Kahlua2's (`kahlua2`, no install at all). No JVM and no game start, so a whole suite takes seconds.

```toml
[unit]
tests = ["tests/unit/test_*.lua"]  # globs from the root: `*` any name's characters, `**` any folders
roots = ["Contents/mods/MyMod/42/media/lua/client", "tests/unit"]
environment = "pz"
args = []                          # every file's ARGS
timeout_s = 180                    # one file's time
# pass = "^\\d+ passed, 0 failed$" # a line every passing file prints (a regular expression)
# fail = ["^not ok"]               # lines no passing file prints
doubles = true                     # require "stagehand/doubles": game doubles from the game's own API
```

Each file runs in a fresh state of its own, so nothing one file puts in place (globals, stubs, loaded modules) reaches another. Files run from the project's root. A file gets `ARGS`, `clock()` and Lua 5.1's `package` table with a `require` that works as Lua 5.1's does, so a test can stub a module before requiring the code that uses it and the same file runs under Lua 5.1 and in the game's Kahlua alike:
- a module already in `package.loaded` (anything but nil or false) is given back as it is;
- else `package.preload[name]` loads it, or the first file a `package.path` template names (`?` the name, relative to the project's root), or the first `<name>.lua` in the roots, then the file's own folder, then (in `pz`) the game's own `media/lua` folders, so a double beside a test comes before the game's module of that name;
- a module that requires itself while loading stops with Lua 5.1's "loop or previous error" message. `package.loaders` is not used.

A file passes when it runs to its end without raising, and, where the project sets them, when its output holds the pass pattern and no fail pattern. A file past its time is asked to stop at its next call or loop, and fails even if a `pcall` in it caught that; one that does not stop within 10 s more (held in a native function) ends the run, and the files left are reported unfinished.

#### Game doubles

With `doubles = true`, a test can `require "stagehand/doubles"`: stand-ins for the game's Java objects and global functions that can only be what the game has. So a double cannot hide a method the game lacks, the way a hand-written double can. stagehand reads the game's API from its install with no JVM, and reads Kahlua's own rules from the game's code rather than writing them down:
- **Classes:** exactly those `exposeAll` hands to `setExposed`, directly or through the helpers it calls, since the game's exposer overrides Kahlua's `shouldExpose` with membership of that set. Exposure that happens only under `Core.debug` is left out, as are classes the exposer refuses outright. A class exposed a method at a time has just those methods.
- **Instance methods:** Java's `getMethods`, read from the jar and, for the JDK's types, from the Java runtime the game ships. Static methods, those marked `@HiddenFromLua` and the `Object` methods the exposer refuses are left out.
- **Class tables:** static methods, static fields, and `new` where there is a public constructor on a concrete class.
- **Globals:** the global functions, and the names the game's Java sets (`Events`, `Hook`), the registrars it calls included.

A class is named by its simple name, or by its full name with dots (`zombie.scripting.objects.ItemKey.Food`). A simple name that several exposed classes share is refused with their full names, since which one the game gives that global depends on the order it exposes them in.

Each run says how many classes and globals it read; a class with a supertype in neither the jar nor the runtime is unchecked, and the run names that supertype. With no install the run is NOT RUN; an install whose API cannot be read fails it.

```lua
local D = require "stagehand/doubles"
local axe = D.double("HandWeapon", {})
local player = D.double("IsoPlayer", { getPrimaryHandItem = axe, getX = 10 })
D.double("IsoPlayer", { getPrimaryItem = axe })  -- raises: IsoPlayer has no method getPrimaryItem (did you mean getPrimaryHandItem?)
player:getY()                                    -- raises: IsoPlayer:getY was called, but this double does not stub it
D.stub("getPlayer", function() return player end)  -- only a global the game has
D.strict()                                       -- every game global the test left undefined raises when called, naming itself
D.instanceof(player, "IsoGameCharacter")         --> true
```

- `D.double(class, stubs)`: an instance of one of the game's classes, a userdata as the game's own objects are. Each stub is a function, or any other value for a method that returns it. A method of the class left unstubbed raises when called. A name the class does not have reads as nil, as on the game's own objects. A real method may be stubbed anew by assigning it. As on the game's objects, the metatable's `__index` is a table of methods, where code may hook one (`getmetatable(obj).__index.update = ...`).
- `D.class(class, stubs)`: the class's table, with its static methods (stubbed as for an instance), its static fields (values as they are) and `new`. Like Kahlua, it puts the table at the class's full name, building the tables on the way, and at its simple name when only one exposed class has it. Assigning a name the table cannot have raises.
- `D.stub(name, value)`, `D.strict()`: the game's globals, only those it has. `strict` stands in for the global functions, and leaves the tables the game's Java sets for the test to stub.
- `D.instanceof(object, class)`: what the game's `instanceof` would answer. That is true for the double's class and the exposed classes above it, a nested class named `Outer$Inner`; a class Kahlua does not expose is never one.
- `D.methods(class)`, `D.has(class, method)`, `D.checked(class)`: what a class has. An unchecked class's doubles take any method.

- `stagehand unit [files...]` runs the files named, or else every file the globs find. `--only <text>` keeps the files whose path holds it.
- `--arg <value>` (repeatable) adds to every file's `ARGS` after the project's own.
- `--timeout <s>`, `--instructions N` (each file's limits), `--workers N`, `--deadline <s>` and `--profile <name>` work as they do elsewhere. A unit run is light: it keeps to the lab's cores and priority under the guard, but takes no heavy slot and waits for no memory.

Each run writes `unit.log` (everything, by file), `files/<n>-<name>.log` (each file's output as it prints it, then its error and traceback), `report.json` and `report.md` into `--evidence <dir>` (default `.lab/unit-<time>`). It exits 0 when every file passed, 1 when one failed (or the run could not be set up: no `[unit]`, no files, a bad pattern), 75 when it did not run (no install for `pz`, or for the doubles' API) or the guard stopped it, and 130 when it was interrupted.

### Hermetic simulations

`stagehand sim` plays a mod's own model of its world outside the game, round by round, in kahlua-rs. No game process runs, so it is fast; in the `kahlua2` environment it needs no install at all, and in `pz` only the install's own `stdlib.lua`. `[sim]` in `stagehand.toml` names a Lua module that returns the scenarios and how to play a round of one:

```toml
[sim]
module = "Sim"                     # found through the roots, as `require` finds it
roots = ["tests/sim", "Contents/mods/MyMod/common/media/lua/client"]
environment = "pz"                 # the game's own Kahlua, read from the install; "kahlua2" for upstream's
baseline = "tests/sim/baseline.toml"
rounds = 10                        # rounds per scenario until the baseline records some
seed = 0
```

```lua
local Sim = {}
Sim.scenarios = { "lone-shambler", { name = "pack", zombies = 4 } }
function Sim.play(scenario, round, settings)
    -- Build round `round` of the scenario (a variant of it: positions, luck), play it, judge it.
    return { passed = true, fingerprint = 12345, metrics = { kills = 3 }, note = "anything worth keeping" }
end
return Sim
```

`play` returns `true`, `false` or a table with `passed`. The table may add a `fingerprint` (anything that prints, the same whenever the round goes the same way), numeric `metrics` (summed into the scoreboard) and a `note`. A round that raises fails its scenario whatever the record says, since it is a defect rather than a round lost, and its message goes into the report. Every round starts with `ZombRand` and `ZombRandFloat` seeded from the run's seed, the scenario's name and the round, each mixed in by the generator itself, so other seeds give unrelated rounds. They draw what `java.util.Random` would; `math.random` is reseeded too. So a round goes the same whichever worker plays it and whatever was played before it, as long as `play` keeps no state of its own from one round to the next. To check that, each worker plays its first round once more after its others, and the run fails if that round goes another way. Rounds are shared out among worker threads, one per core the machine's configuration gives the lab. The run is a heavy one: it takes a heavy slot, waits for memory and runs under the guard.

- `stagehand sim` holds each scenario to its record: it must pass at least as many rounds as the baseline file records (every round while it records none). Every hunted round in the baseline is played too, and one recorded as passed must still pass.
- `--record` writes what the run measured into the baseline file, with the seed it was measured under, and the run is held to that new record. The report's `record` check lists what changed, a record that went down marked `(lowered)`.
- `--hunt N` plays the N rounds past the recorded ones and names every one the mod loses; with `--record` they join the baseline as hunted rounds, open targets every plain run plays.
- `--rounds N`, `--first R`, `--seed S` or `--set KEY=VALUE` (handed to `play` as `settings`) make a run off the record, in which every round played must pass. `--only <text>` keeps the scenarios whose name holds it.
- `--compare <run>` checks every round this run and another both played (from another environment, machine, worker count or build of the mod) for the same outcome, fingerprint and metrics, and names the first round that differs in each scenario.
- `--workers N`, `--instructions N` (a limit for each worker), `--deadline <s>`, `--no-wait`, `--wait-max <s>` and `--profile <name>` work as they do elsewhere.

Each run writes its evidence into `--evidence <dir>` (default `.lab/sim-<time>`): `sim.json` (every round: outcome, seed, milliseconds, fingerprint, metrics, note, worker), `sim.log` (everything the workers printed), `report.json` and `report.md`. It exits 0 when every check passed, 1 when one failed, 75 when it did not run or the guard stopped it, and 130 when it was interrupted.

### Game facts

`stagehand facts` reads the values a mod takes from the game straight from the installed game's classes and data files, with no JVM, into a generated Lua module, and fingerprints the engine code the mod relies on, so a game update that changes that code stops the lab until someone has read it. A value is exactly what the installed game holds and hands to its own Lua, or the run refuses it and says why. `[facts]` in `stagehand.toml` names both:

```toml
[facts]
module = "Contents/mods/MyMod/common/media/lua/shared/MyMod/GameFacts.lua"
fingerprints = "tests/facts/fingerprints.txt"

[[facts.value]]
name = "bite.reach"                      # dotted: the module's nesting (GameFacts.bite.reach)
field = "zombie.ai.ZombieRules.REACH"    # a field's compile-time constant, a number, a boolean or a string

[[facts.value]]
name = "lunge.delay"
method = "zombie.ai.ZombieRules.lunge"   # a method's numeric literals, every overload's in turn by descriptor,
literal = 2                              # and this one of them (0 is the first)

[[facts.value]]
name = "melee.hit"                       # an AnimSet node in the game's media folder, as the game binds it
xml = "AnimSets/player/melee/1handed/1HDefault.xml"
path = "m_Events[m_EventName=AttackCollisionCheck]/m_TimePc"

[[facts.value]]
name = "axe.damage"                      # an item script: the block `item Axe` in `module Base`
script = "Base.Axe"
key = "MaxDamage"                        # `block = "evolvedrecipe"` for an evolved recipe

[[facts.value]]
name = "bottle.capacity"
script = "Base.WaterBottle"
key = "component FluidContainer/Capacity"

[[facts.value]]
name = "ui.type"                         # a translation as the game's text lookup returns it (`language = "EN"` unless given)
translation = "IGUI_invpanel_Type"

[[facts.watch]]
code = "zombie.ai.ZombieRules.lunge"     # a method with all its overloads, or a class's every method as Class.*
note = "the lunge's timing in Model.lua"
```

Each data file is read by the rules of the game code that loads it, and the run watches that code itself, so a game update that changes how a file is read stops it until `--accept-engine`. A project with such values must name `fingerprints`.
- **XML:** AnimSet nodes, with their `x_extends` (a path from the node's folder, matched without regard to case as the game matches it, or a GUID in `fileGuidTable.xml`) and `x_include` resolved as the game's `PZXmlUtil` resolves them, then each value typed as the game's JAXB binding types its field: a float as Lua sees the game's float, a string as a string. `AnimSets/Defaults.xml` is read as the game's animator reads it. A `path` names elements from the root down, `a/b`, each `name`, `name[n]` (the n-th, from 0; events in the order the game sorts them) or `name[child=text]`, and must come to one element. An enum is refused unless `as = "string"` asks for its name; an element the game binds to no field, and any other XML file, are refused.
- **Scripts:** the `.txt` files under `scripts` are read as the game's script manager reads them (folders named `tempNotWorking` and `.tmx` files are passed over), and an item's value is the field its loader stores, as the finished definition holds it after the game's own post-load passes (a fluid container's capacity raised to the game's minimum, for one). It is not a getter's result scaled by the sandbox's settings. A value the game rewrites later, from a world sprite or a model or item lookup (a moveable's weight, `StaticModel`, `MagazineType`), an item the game would not load (obsolete, disabled, or with an assignment its loader cannot take), and a block defined in more than one place are refused. Item and evolved-recipe blocks are read; other kinds are refused.
- **Translations:** a key is looked up in the table the game routes it to by its prefix, through the language, its base language and English as the game falls back, and returned as the game's own lookup returns it to Lua (`<br>` as a line break, `%%` as `%`, `%1` as `%1$s`). A key with no routed prefix names its table with `file` (`ItemName`, `EvolvedRecipeName` and the like).
- **Types:** a number, boolean or string as the game holds it. `as = "number"`, `"boolean"` or `"string"` asks for another form where the game's value has one.

- `stagehand facts` writes the module, each value with a comment naming where it was read, and the fingerprints file, each watched piece of code with its hash and its note. A method a value is read from is watched too, so a game update that moves its literals stops the run rather than changing the value unseen.
- When watched code is not as the fingerprints file records it (changed, or not fingerprinted yet, as on the first run or with the file gone), it writes nothing, names the code and its note, and exits 1: read that code, mend what the note names, then run `stagehand facts --accept-engine`. Watched code the game no longer has stops every run, accepted or not, until its watch is moved or removed (the Java runtime's own code is read from the runtime the game ships beside its jar). A note changed in `stagehand.toml` needs no accepting.
- `--check` writes nothing and exits 1 when either file is not what the game and `stagehand.toml` give now: a value or a fingerprint that changed, code watched but not yet fingerprinted or fingerprinted but no longer watched, or a file edited by hand.
- `--game <dir>` names the install, as elsewhere.

A fingerprint hashes the code's instructions with what they load, call and touch, a call site's bootstrap method and arguments by what they are (a string concatenation's recipe, the method a method reference names), a lambda's body inlined where the code makes it however deep it nests, its branches (by instruction, not offset), its exception handlers and the method's access flags. It leaves out line numbers, local variable names, the layout of the class's constant pool (so `ldc` and `ldc_w` count as one, and so do a bootstrap entry's places in the table) and the numbers javac names lambdas by (`lambda$run$3`, counted through the whole class: a lambda is numbered by where it first comes in the code instead, and `Class.*` takes the class's synthetic methods without their names), so the same code rebuilt keeps its fingerprint. An enum switch's table, which javac puts in a class of its own (`Outer$1`) and fills in that class's static initializer, counts as part of the code that reads it. An anonymous class's methods are that class's own: watch them as `a.b.Outer$1.*`. A string constant holding a lone UTF-16 surrogate is hashed by its exact units (from this version on: a class with one, such as Guava's `CharMatcher$Invisible`, asks once for `--accept-engine`).

The module is Lua 5.1 that the game's Kahlua reads alike: a float as the double the game's Kahlua gives Lua for it (`0.72f` as `0.7200000286102295`, a negative zero float as zero), a boolean as `true` or `false`, a char field as its code, a double's negative zero, NaN or infinity computed, a string's bytes in UTF-8 with anything outside printable ASCII written as `\ddd`, and a key that is a reserved word quoted. A long beyond 2^53, which a Lua number cannot hold exactly, a name inside another value's or given twice, and a field set in code rather than by a constant (read it as one of a method's literals) are refused. It exits 0 when everything is as the game gives it (and written), 1 when something differs, is refused or the configuration is wrong, and 75 when there is no install to read.

### Game sessions

A session starts the game's own dedicated server on loopback with free ports and a random admin password. Use `--clients 0` to run server commands and test server-side mods without a display. With zero clients, `--no-display` is a no-op and there is no client agent. Opt into the lab's server agent with [`--director --clients 0`](docs/native-lab.md#playerless-control). The `session-start` event's `display` flag says whether the session is configured to create client displays, not whether a display has started. Scenarios that need a survivor, client Lua or UI need a client. Each client uses a private X display and requires `Xvfb` and `xdotool`, unless it starts with no display (`--no-display`, below). A single-player session (`--single-player`) is one game with no server at all: the real game, its world and its player in one process. The server and each client have their own caches, with a private temporary directory and fallback home for each game process. The lab's fixture mod (`StagehandLab`, carried in the binary) is loaded beside the mods under test. For multiplayer, Stagehand stages the requested mod trees once per startup attempt and copies those staged bytes into each client's cache before any game process starts. This does not attest which files the game loaded. A session waits for a heavy slot and for memory, and the guard watches all of its processes together. Sessions require Linux, a local install of the game and the game's terms accepted once in your own game. The lab copies that recorded acceptance into client caches.

- `stagehand session --evidence .lab/run1 [--mod <dir>]... [--clients N] [--profile <name>]` starts a session and keeps it until `stagehand stop`, Ctrl-C or the guard ends it, or it gives up its slot after `locks.idle_s` without a request while another project waits (see [Waiting in line](#waiting-in-line)). Other options:
  - `--window WxH`: the clients' window, which may be smaller than the game's options allow.
  - `--software-gl`: Mesa on the lab's own cores, off the graphics card.
  - `--debug`: the game's `-debug` flag.
  - `--server-ini KEY=VALUE` and `--sandbox <SandboxVars file>`: settings for the server and the world (by default, a quiet world with no zombies of its own).
  - `--server-heap` and `--client-heap`: positive maximum JVM heap sizes in MiB for roles that launch. The starting heap never exceeds its maximum. A heap cap does not cap total process RAM or guarantee the world can load.
  - `--seed`: the world's generation seed.
  - `--single-player`: one single-player game and no server. The fixture starts the world from the main menu the way the menu's own quick start does, on the game's default sandbox with `--sandbox` (or the quiet world) laid over it, and puts the player on `--start X,Y,Z` (or `MAP:X,Y,Z`; by default the vanilla map's open ground the game's Turbo Save Test debug scenario starts on). Send its commands to `client0`. A roster has no meaning here and is left out.
  - `--no-display`: the clients start with no display at all, through stagehand's lab-only Java agent ([agent/README.md](agent/README.md)): GLFW's own null platform with software OpenGL (OSMesa: the system's, else the newest Steam Linux Runtime's that loads on this machine; by default discovery tries loading only after admission), and the loading screen's click answered where the game reads it, on the game thread. No X server and no input tool is needed. This mode does not produce usable screen pixels or accept OS input. A successful in-game screenshot call is not pixel evidence either; test mods that read drawn pixels with a private X display and full drawing. An `agent-pixel-fallback` event means a notice that the agent kept pixel work appeared in the owned client's output. It does not fail ordinary gameplay; absence of the event does not prove suppression. Software OpenGL keeps every texture in the machine's memory, so these clients also turn on the game's own texture compression (`textureCompression`, an option any player has): measured in a single-player session, the game took 4.4 GB instead of 6.9 GB once loaded, and its moments took the same frames and world time.
  - Linux lab only: `--osmesa-witness SHA256` is an opt-in handoff for one stock `--single-player --no-display --tick wall --attempts 1` launch, not a general alternate loader. Use a fresh private evidence directory, scrub loader variables, and stage exactly one digest-pinned Steam runtime under the isolated HOME. Discovery does not load the renderer or fall back. After admission and command preparation, Stagehand publishes `renderer-request.json` with a new challenge and the image identity and path digests. A **trusted independent controller** must check the actual prepared view, including both links, provenance and the complete dependency search, retain its own evidence, and atomically publish a private regular `renderer-receipt.json` (v=1, request_sha256 of the exact request bytes, evidence_sha256 of that retained evidence). The five-second deadline includes final consistency checks. Missing, invalid or stale responses refuse launch. The receipt correlates a trusted controller's decision; it is not authentication or proof that the JVM loaded those libraries or made a rendering context. No controller is bundled and ordinary discovery does not provide that proof.
  - `--tick wall|max|N` (single-player only): how the game's frames take their step of game time. `wall` is the game's own way, where each frame's step is the wall time it took, so a slow frame is a big step. A fixed tick makes every frame exactly 1/60 s of game time whatever it costs the machine, so the machine slows down instead of the game taking a bigger step: `N` targets N game seconds per wall second (`1` is real time; from 0.05 to 10000), `max` as fast as the machine allows. The agent fits the game's frame timing (its `FPSTracking`, the game thread's loop, which then runs one frame a pass, and the frame rate the game's code assumes, held at 60), each change checked first against the code it expects; a game whose code is not as expected ends the session rather than run on the wall clock. The game's gameplay timers read game time too: every `System.currentTimeMillis()` in its AI, characters, world, populations, vehicles and their physics, items and their transfers, world sounds and the engine's own throttles (`UpdateLimit`, `UpdateTimer`), on every thread, so a lunge's timing, a cooldown or a throttle lasts the same game time at any speed. So do Lua's `getTimestamp`, `getTimestampMs` and `getTimeInMillis`, which mods and the game's own timed actions time things with: a mod measuring a budget inside one frame with them sees no time pass. A fixed-tick run warns on stderr, records a `clock-limit` event with `intra_frame_time=false`, and includes the warning in the scenario session check. Use `--tick wall` to test code that yields when a deadline is reached during an update. Even `--tick 1` freezes those getters between frame boundaries. The game's worker threads keep in step with the tick too: the pathfinders' 50 ms cycle, lighting's own frame rate, chunk streaming's and the region worker's polls are game time, every cycle they run happens between two frames, and the game thread normally waits between frames for workers that are due or active. This can make delivery more consistent: the same survivor's walk took 264 frames flat out and at real time, and a walk traced frame by frame matched at every point. Left out of step, as in the stock game: the streamer's saves of the players' and vehicles' databases, and a worker waiting for the game thread to run a task for it (chunk saving does). When the game clock stalls across two seconds of worker checks, the agent can release workers during loading. After the first player update strict scenarios disable that fallback. Other fixed-tick runs log the first release during play. Separately, the game thread logs `lockstep: <thread> still at work` if the game thread has waited five seconds for it. Strict scenarios keep waiting at that boundary. Otherwise the frame goes on without the worker. In multiplayer the server owns the clock, so a fixed tick is refused there for now; the world's clock speed (`lab speed`, below) is the server's.

  - `--dice N` (where the lab's agent runs: single-player, `--no-display` or a fixed tick): the seed of the game's chance, by default made from `--seed`. The game's generators (its `Rand` and Lua's `ZombRand`) are seeded from it, and so is every `new Random()`, `Math.random()` and shuffle of the game's and its Lua's own; for the fitted Rand and Lua generator reads, each worker gets a stream based on its thread name only after the first fixed tick. Wall-clock sessions keep the game's generators for these reads. Shared helpers such as `Math.random()` and constructor seeding still depend on the order of calls. Live reseeding does not rewind a `Random` object the caller already created. For live reseeding with `send client0 dice N`, use integers from 0 through 9007199254740991. Larger integers can change when converted through Lua numbers; use `--dice N` at launch for exact 64-bit seeds. Lua sees the dice as `StagehandDice` (`on`, `seed`, `reseed`). Measured, one zombie spawned six squares from a survivor at 9:00 after `dice N`, six rounds in one session: the seed decided the zombie's pace every round (about 0.64 squares a second with seed 7, 0.41 with seed 8), and rounds from the same seed reached the lunge within a few frames of each other (310 to 341 frames with seed 7, 421 and 425 with seed 8). What the dice do not hold still moves a round by those few frames: where it starts in the workers' cycles and what earlier rounds left behind.
  In a game with a fixed tick, `send client0 tick [max|N]` asks for another rate and says what was achieved since it was last asked (frames, game and wall seconds), `clock` adds the tick and its frames, and the fixture's 5 s heartbeat in the event log carries the rate achieved. The game's Lua sees the tick as the table `StagehandClock`. Measured in a single-player session with no display (`--single-player --no-display --tick max`, world not drawn, `render none`), the same survivor idling 600 frames, walking eight squares and eating an apple took 600, 264 and 291 frames and the same world time to the fifth decimal paced at real time (`tick 1`) and flat out (`tick max`); two hours of sleep took 218 and 217 frames (one frame at sleep's speed is about half a minute of world time). A shambler that has spotted the survivor took 1444 and 2302 frames to reach it in two rounds at the same achieved speed: the game's own chance, unseeded, so behaviour that rolls dice is judged over many rounds, not one. How fast `max` runs depends on what each frame costs. With a display, or before the agent dropped the pixels, that was drawing: the game thread waited 17 of every 20 seconds for the render thread clearing framebuffers and rasterising in software, and the world drawn ran 7 frames a second on 12 cores. With no display the agent tries to omit the stock OpenGL calls identified as only writing pixels ([agent/README.md](agent/README.md)), and the same session with the world drawn ran at 5.0 times real time (300 frames a second) on two shared cores at the lowest priority, its render thread idle and the game thread the limit; the survivor's idle, walk, eat and sleep moments took the same frames and world time as before at real time, and at 5 times real time the walk took 273 frames instead of 264, the path arriving later from the wall-clock pathfinder (above).
- Who the clients are: by default client 0 logs in with the server's admin account and the others as `labplayerN`. A roster names every client in order instead: each an ordinary player (`user`) unless given another role, under a username of its own (`labplayerN` unless given), while the server keeps a console admin of its own. It goes in `[session]` of `stagehand.toml` (read with `--root`) or of a scenario file:

  ```toml
  [session]
  clients = [
    { username = "Lab Friend One", role = "user" },
    { username = "Sender" },
  ]
  ```

  or on the command line, one `--client ROLE[:USERNAME]` a client in order (`--client 'user:Lab Friend One' --client user:Sender`). The command line's roster wins over a scenario's, and a scenario's over the project's. Scenarios played in one session must ask for the same accounts; one with no roster (no `[session]`, or no clients in it) plays under the session's. `--clients N` must match the roster's length. Before anything starts, each username is checked against the game's own rules (2 to 32 characters, no space at either end, none of `;@$,\/.'?"` and no line break of any kind, nothing starting with `admin` but `admin` itself, no two alike regardless of case), and each role must be one word. Once the server answers, and before any client starts, it checks each name and role too (its word filter, a non-ASCII name the server does not allow, a role that may not log in): a refusal fails the run at once (exit 1) as the configuration's fault, with no new try. The server then makes each account with a random password and gives it its role; the game echoes those commands, passwords and all, into its own logs in the session's evidence. The fixture names each client's character after its account as the game loads it, before the game's chat takes the name in, so chat and whispers reach the name the others see (without it, a whisper between two lab clients was not delivered). An ordinary client moved by the lab's verbs (`tp`, `enter`) may be kicked by the game's speed anti-cheat, which spares only roles that may teleport or move fast: `--server-ini AntiCheatSpeed=3` has it only log (1 bans, 2 kicks, 3 logs, 4 is off).
- `stagehand send --evidence <dir> <target> <verb> [args]` sends one command and prints its answer. The target is `server`, `client<N>`, `console` (the server's own admin console) or `lab` (`lab speed <N>`, `lab status`).
- At startup, `session`, `scenario` and `selftest` report each client's readiness time and the average FPS it reported at that moment, when available. This is the time the lab waited on that client, not the whole session startup or an estimate of its later speed. The lab's `up` event keeps `what` and `after_ms`, and adds a numeric `fps` when the client reported a valid one. Server-only sessions have no client readings.
- `stagehand stop --evidence <dir>` ends a session through its owner. If the owner is gone, it verifies the recorded process groups' identities, stops their known members, and checks that they exited. It reports groups that could not be verified instead of signalling an old process-group number.
- `stagehand log --evidence <dir> [--kind K]... [--source S] [--follow] [--json]` reads the session's event log, `events.jsonl`:
  - every command and answer, with sequence numbers;
  - the fixtures' events, with a heartbeat of the clock, its speed and the frame rate every five seconds;
  - errors from the consoles;
  - every guard decision.
  The text view shows elapsed time since the log was opened. JSON records that monotonic time as `since_ms` and
  Unix epoch milliseconds as `t_ms`. These are not game time. Concurrent emitters can append out of timestamp order.
  Raw console bytes observed by the lab are kept as `<source>-full.log`. Console reads and wire lines are bounded; a
  console gap (including unverified rotation, an oversized wire line, or an unfinished final line) keeps the raw bytes
  available but makes the typed event evidence incomplete. A console gap or event archive write failure prevents
  a passing scenario report, even when it happens during the final console drain after the last step. A fatal console
  message or guard stop first seen at shutdown also prevents a pass and disqualifies that session’s throughput.
- `stagehand scenario --evidence <dir> <file.toml>...` plays scenario files in one fresh session. Give the run a new evidence directory. If startup produces files and then fails, Stagehand keeps those files in a fresh sibling named `<dir>.failed-<n>` and skips occupied backup names. Each step is one of `send`, `console`, `speed`, `wait_s` or an `event` to wait for. Only `send` accepts `fails = true` to require a negative reply. A `send` step can check a substring of the recorded reply with `expect`, or the entire reply with `expect_exact`; use only one. The run writes `report.json` and `report.md`. If Ctrl-C or a terminate signal interrupts startup or a running scenario after admission, the report says `STOPPED`, the run does not retry, and it exits 130. A machine guard stop still exits 75. See `crates/stagehand/src/scenario.rs` for the format.

  Use `then_event = { kind = "stock", field = "count", equals = 2 }` on a successful `send` to require a separate observation of that exact command. In a lab fixture, use `Stagehand.observation("stock", playerOrNil, { count = 2 })` at the point where the game state is actually observed. A callback that runs after the command returns must pass the captured `Stagehand.current` sequence as the fourth argument. The wait sees observations printed before or after the ACK, accepts only that command sequence and expected source (the command's side by default), and shares the step timeout. The receipt includes the actual fixture tick count, game world age and, when present, the account name. Plain `EV` messages and old observations cannot satisfy it.
  Add `--require-lockstep` to a single-player fixed-tick scenario to wait for late workers at the frame boundary and fail a run that otherwise passed if the finished client's output shows that the agent let a frame continue without a worker or turned off the fixed clock. The verdict is recorded in the scenario report after the client has stopped. Missing or unreadable log evidence also fails the check. After the first player update strict mode disables the stalled-clock fallback. Startup and action deadlines still apply. A quiet log does not establish determinism. Skipping world rendering can change which zombies update.
  For a single-player example that checks the exact item state at each reply, see [Equip and wear](docs/scenarios/equip-wear-sp.toml). For a stock two-client example with literal account names and separate server/client evidence after a queued action, see [Named action](docs/scenarios/named-action-mp.toml).
- `stagehand selftest --evidence <dir>` plays the lab's own scenario with at least one client. It exercises the fixtures on both sides, requests a dedicated-server multiplier of 1000, checks a server readback between 500 and 2000 and a client heartbeat of at least 100, and tries every render level. This does not measure elapsed 1000x world time or verify that game systems can keep up.

`clear [radius]` measures horizontal distance from the first living player on any floor and defaults to 200 tiles. It refuses to run without a living player. Only `clear all` removes every zombie in the engine's resident list, even in a zero-client lab; it does not load chunks or touch the virtual population.

- `stagehand scenario --fresh-rounds 3 --evidence .lab/baseline --attempts 1 --no-wait a.toml b.toml` repeats the complete ordered suite in 1–32 independently admitted game sessions. Each round has its own game cache, control and evidence under `round-01`, `round-02` and so on. It waits for the previous session's teardown before starting the next one and stops at the first non-passing round. Remaining rounds are NOT RUN. The root `rounds.json` measures passing rounds against elapsed wall time, including admission, startup, assertions, verification and teardown. If supplied, `--require-lockstep` must pass separately in each round. This is a cold-session baseline, not an in-process reset or a guarantee of bit-identical simulation.
  With `--mod`, the first staged selection pins the mod IDs, relative file names and bytes for the batch, including startup retries. A changed snapshot is refused before starting a game, and the digest is retained in each accepted attempt and the root `rounds.json`. A drifted batch retains its earlier valid round counts but does not report a comparable throughput rate.
  `--wait-max` limits each independent slot/memory admission, not the entire batch; `--no-wait` avoids queue time and `--attempts 1` avoids startup retries. `scenario` has no batch-wide `--deadline` option. Keep `--evidence` outside any selected `--mod` directory so later rounds cannot copy earlier results as mod input. The [fresh single-player smoke](docs/scenarios/fresh-rounds-sp.toml) checks native inventory, fixture and dice state and leaves controlled mutations that must not appear in the next round. It requires an installed game and its normal runtime.

- `stagehand scenario --reset reset.toml --evidence .lab/reuse a.toml b.toml a.toml` explicitly reuses one session and runs the same scoped reset before every listed case, including the first. Use 1–32 cases and 1–3 startup attempts. A reset may have up to 16 steps with up to 300 s of declared waits/timeouts in total, and runs only once per case. The entire reset must pass. End it with a separate readback command after your mutation, using a successful `send` and an exact `then_event.equals` on an observed state field. Stagehand checks that the typed observation belongs to that command and that the field is from the payload, not receipt metadata such as the update, world age, or actor label. The fixture author is responsible for measuring the state being reset. A lost or failed reset records the untouched cases as NOT RUN and closes the session. An ordinary case assertion failure does not stop a later independently verified reset. A stopped session or a dispatched command without a timely acknowledgement ends reuse, since a previous command could still have effects after the next reset readback.
  The [stock single-player inventory example](docs/scenarios/warm-inventory-reset-sp.toml) deliberately mutates one test-owned item in A→B→A and observes it afresh each time. Reuse does not rewind the rest of the world or clear arbitrary mods. `--reset` cannot be combined with `--fresh-rounds`; normal shared scenarios are unchanged. The warm `rounds.json` uses one case as a round and counts wall time through teardown; it is comparable to cold throughput only for the same unit of work. With `--require-lockstep`, the overall session must pass the finished-log check before strict passed-rounds/per-hour figures are reported.

  **Single-player checkpoints are not supported.** A new single-player session creates a fresh world in its private cache and refuses an existing `--evidence` directory. `--reset` runs the authored steps in the still-running world; it does not save or reload it. Client teardown does not verify that a save finished, so cache files and the `session-end` event do not prove that the world can be reopened.

  Both summaries distinguish `attempted_rounds` from `measured_rounds`: for cold, a whole suite needs a pass/fail verdict for each case; for warm, each case is a round. A stopped or unrun case supplies no verdict. If requested, the relevant finished lockstep check must pass. A known raw event archive write failure excludes the affected cold round or all rounds sharing that warm archive, even if the case verdicts are available. With no measured rounds, `throughput_available` is false and `passed_rounds_per_hour` is null; 0.0 means measured work had no passes. A partial run may report the earlier measured rounds against all elapsed time; use the counts and reports to distinguish it from a complete run. These are coordinator measurements, not independent proof of a native game run.

The fixture's verbs (`verbs` lists them on each side; a mod adds its own with `Stagehand.register("verb", fn)` from a fixture mod of its own):

| Side | Verbs |
|---|---|
| both | `ping`, `verbs`, `lua <chunk>`, `run <file>`, `clock`, `observe <fullType> [--to account]` |
| server | `check-account <role> <username>`, `players`, `observe-square <x> <y> <z>`, `observe-region <x> <y> <z> <w> <h> [--structured]`, `spawn <dx> <dy> <n> [shambler/fast/sprinter/crawler] [spread] [dz]`, `clear [radius]`, `heal`, `stat <NAME> [value] [--to account]`, `injure <BodyPartType> <kind> [value]`, `give <fullType> [n] [condition] [--to account]`, `drop <fullType>`, `door`, `window`, `rope`, `alarm`, `car <dx> <dy> [door/window] [seat] [script]`, `uncar`, `hour <0-24>`, `sandbox <Option> [value]` |
| client | `status`, `tp <x> <y> [z]` (answers once the ground has loaded), `equip`, `wear`, `unequip`, `busy [ticks]`, `sit`, `idle`, `activity`, `aim`, `terrain [radius]`, `act <read/eat> [fullType]`, `enter [seat]`, `render <full/bare/none>`, `frames <uncapped/N>`, `debug <Option.Name> [true/false]` |

`give` and `stat` keep using the first living server player unless `--to` names an exact, unique living account. The rest of the command after `--to ` is the account, including interior spaces and punctuation. `observe` records that side's recursive item count and hunger as a command-correlated `player-state` observation; a client can only read its own survivor. Named `give` also records `given` on the authority after adding the items. That receipt does not prove that a client has received them.

`observe-square` reads one exact resident tile on the dedicated server (`server`, including `--clients 0`) or in single-player (`client0`). It returns the authority, integer coordinates, number of ordinary square objects and moving objects, and the numbers of zombies, animals and players in that moving list. An unavailable tile fails instead of reporting zero; this cannot distinguish a tile that has not streamed from one that does not exist on that floor. It never moves a survivor, loads a chunk, changes actor simulation or produces pixels. The counts describe this update, not the whole chunk or unloaded population. [Empty-server negative control](docs/scenarios/observe-square-empty-server.toml) and [single-player resident control](docs/scenarios/observe-square-sp.toml) are separate native acceptance scenarios; only a loaded target with zero players would prove the playerless positive case.

`observe-region <x> <y> <z> <w> <h>` samples up to 8 by 8 tiles on one floor from the same authority. Its row-major `grid` is a comma-separated list of `objects:moving` counts starting at the requested coordinate; `?` means that tile wasn't observed, not that it's empty. Read `coverage`, `observed`, and `unknown` before treating the result as complete. This is a point-in-time probe of tiles the engine exposes, not a camera, a request to stream anything, or proof of a playerless server's ability to keep tiles loaded.

Append `--structured` to keep the same successful ACK and also record a command-correlated `region-readback` observation. This mode needs a finite actual world-age header from the authority; otherwise it fails with `region-observation-unavailable` and emits no observation. Legacy calls do not need that header. Geometry, coverage, tile `total`, `observed`, `unknown` and `grid` are separate fields. A finite header does not prove native readiness or tile residency. This example is for a controlled fixture with two known and two unknown tiles, not a claim about a live map coordinate:

```toml
[[step]]
send = "server observe-region 101 203 -1 2 2 --structured"
then_event = { kind = "region-readback", source = "server", field = "scope_coverage", equals = "server 101,203,-1 2x2 partial 2/4 observed 2 unknown" }
```

`scope_coverage` compares authority, coordinates, dimensions and coverage counts exactly, not the contents of the grid. If tile values matter, use an exact `grid` predicate (or also require the known full ACK result via `expect_exact` on the same step). `all_sampled_lists_zero` is a boolean only for complete samples; missing, partial or no-resident samples never establish zero contents. None of these predicates starts chunk streaming or proves the location will remain resident.

**UI testing:** Stagehand uses the private X display for the loading-screen click. Start a standing `stagehand session --screenshots` to enable `stagehand send --evidence <dir> lab screenshot client0`. The owner saves a raw XWD copy of only that client's lab-owned Xvfb framebuffer under `screenshots/` in the evidence and answers with its relative path, size, dimensions and SHA-256. The screenshot command does not open an X connection or send input; it is unavailable with `--no-display` or zero clients. Opted-in displays use fresh per-display X authentication and do not inherit desktop display credentials. This is not isolation from other processes running as the same user. The evidence filesystem must support Linux anonymous temporary files. The framebuffer can change during a copy, so the file is a snapshot of its bytes, not a guarantee of one untorn rendered frame. General `key`, `click`, `menu`, `ui` and `font-size` commands are still planned ([#27](https://github.com/DevGuyRash/stagehand/issues/27)). `lua` or a custom fixture can inspect game state, but that is not a test of input delivery or drawn pixels.

World speed and drawing:
- **Measure actual elapsed world time:** `stagehand send --evidence <dir> client0 clock-sample 1000` (or `server` for a dedicated server) observes 250 to 10000 wall milliseconds without changing the clock. Its answer and `clock-sample` event report elapsed world seconds, achieved world seconds per wall second, the largest world-age jump between Lua callbacks, and the largest sampled physics and multiplied steps. `updates` counts those Lua callbacks, not completed engine updates. On Build 42.22.2, the world-age getter rounds absolute age to single precision before returning a double; around 365 in-game days its values are about 3.52 game seconds apart. Short jumps can be quantized, so the sample does not certify a native step cap. The fixed clock supplies a monotonic wall source and adds fixed frames and step size; otherwise the game timestamp is used. Compare equal mode/world baselines to measure a speedup. A `setTimeSpeed` setting, an observed world rate, and the fixed-tick simulation rate are separate numbers. A measured world rate alone does not prove hunger, sleep, crops, or decay kept pace.
- **Clock pilot (experimental, stock single-player only):** With a matching Build 42.22.2 engine, opt in at launch with `--clock-pilot --single-player --no-display --tick 1` and no mods or `--debug`. `client0 clock-pilot N [wall-ms]` measures the baseline, tests the game's day-length setter, and attempts a 250–5000 ms calendar pulse toward `N` actual world seconds per wall second (up to 1000), then restores the original day length. This target is not a 1000× multiplier over the usual calendar rate; the result reports the baseline and actual rate separately. It refuses a non-idle survivor, a paused game or unverifiable pause state, inconsistent timing, or a missed target; an interval that overlaps the target tolerance boundary or cannot resolve the 59-second observed step limit is inconclusive. The interval accounts for the getter's output resolution, not earlier engine rounding or missed updates. The Lua observer can only abort after an observation, not before a native step. Do not use it for sleep, with mods, or to certify subsystem fidelity or a hard native step cap.

  `client0 clock-pilot 10x [wall-ms]` instead targets ten times the stock rate measured in that run. Relative targets may ask for more than 1× and up to 1000×, subject to the separate absolute ceiling. The whole achieved ratio interval must fit within 10% of the request, using both baseline and pulse uncertainty. The relative request and its qualifying result must fit within 1000 world seconds per wall second, and a request beyond the safe step plan is refused rather than silently reduced. This does not establish that 1000× relative acceleration is attainable. Bare numeric requests retain their original absolute target and tolerance.

  The rate measurement begins after verified application. Two typed `clock-pilot-boundary-v1` observations with the command's sequence bracket apply and restore readbacks. An ACK alone does not prove the observation arrived. Compare only samples inside a complete, correctly bound pulse; the boundaries do not prove calendar callbacks or every intervening engine update.
- **Clock speed:** `stagehand send --evidence <dir> lab speed 1000` asks the server to use its own `setTimeSpeed`; clients follow on clock sync. It only succeeds if the server reports a multiplier within a factor of two of the request during confirmation. That setting is not measured calendar acceleration or proof that needs, growth, or decay kept pace. Since the native multiplier can enlarge the simulation step, don't use it to test fights.
- **Drawing:** `render bare` turns off the engine's own render switches (models, sprites, characters, vehicles, terrain layers, weather), and its answer names any switch the running game does not know. `render none` draws no world at all, as the game's own map screen does. It is not faithful for zombies and animals: how often the game simulates each of them is set every frame by a cull inside the world's render (`IsoWorld.sceneCullZombies` and `sceneCullAnimals`, read by `MovingObjectUpdateScheduler`), which ranks them by where they are on screen and by their fade, and their fade is kept up to date while they are drawn. With no world drawn the cull does not run, and run anyway it ranks them by stale fades: measured with twenty zombies about a survivor who then moved forty squares, which ones were culled changed with the world drawn and stayed as it was with none drawn. The survivor's own moments (idle, walking eight squares, eating, sleep) took the same frames and world time drawn and not drawn. Flat out it ran 20.8 times real time against 10.6 with the world drawn. `frames uncapped` lifts the client's frame limiter.
- **Tick speed:** the dedicated server's loop runs 10 updates a second, and the game has no setting that changes that.
- **Seen in a live run (Build 42.22, the first selftest):**
  - At 1000x, `setTimeSpeed 1000` took effect at once and the client's clock followed, with its frame rate down from about 20 to about 6.
  - The server's own loop crawled to seconds a frame, and it carried out the next console command about 3 s after reading it. `speed` therefore waits until the server's clock reports the new speed.
  - A client follows the server's clock at the server's next clock sync, a few seconds behind. After `hour`, give the clients a moment before judging their clock.
  - A vehicle the server makes reaches the client a moment later, so `enter` keeps looking for up to 15 s. Lua cannot index the game's own list of vehicles (a Java `Set`), so `enter` finds the nearest vehicle by asking the squares around the survivor.
  - With no world drawn and the frame limiter lifted, the client went from 16 to 94 frames a second in one run. Frame rates swing widely with how busy the machine is (6 to 94 across runs), so they say little on a shared machine.
  - The quiet world can still hold a zombie or two placed by the map, so a scenario that counts zombies clears them first.
  - On a busy machine the game's own client can give up loading ("Timed out waiting for the server to send player data"). stagehand stops at that line, and `scenario` and `selftest` start the session again.
  - `stagehand selftest` passes all 28 steps (`.lab/selftest-8`).

`hold` exits with the command's own status. It exits with 75 when the run did not start (`NOT RUN`, with the reason) or the guard stopped it (`STOPPED`, with the reason), and with 130 when it was interrupted. A 75 is the machine's doing, not the run's, so a script may try again later.

### Calibration and conformance

Some of what a mod's model needs is in no file, and only play shows it: how long something takes in the running game, how far a thing moves, how often an outcome happens. `stagehand calibrate` turns the session runs a mod's lab recorded into measured values the mod ships, and `stagehand conform` says, kind by kind, whether runs the values were not made from still fall where they say, so fidelity work goes where the game does not do what was measured. `[calibrate]` in `stagehand.toml` names the module, the runs, and each measurement: a field of one kind of event a fixture writes into the session's `events.jsonl`.

```toml
[calibrate]
module = "Contents/mods/MyMod/common/media/lua/shared/MyMod/Measured.lua"
runs = [".lab/first", ".lab/second"]  # session evidence folders inside the project, from its root
# aside = "tests/measured-aside.jsonl"  # every reading set aside (default .lab/calibrate/aside.jsonl)

[calibrate.measure.cycle_ms]
event = "cycle"                    # the event's kind
source = "client0"                 # only this process's events (every source's when left out)
field = "duration_ms"
min = 0                            # inclusive validity limits: a reading beyond them is set aside
max = 60000
sampling = "reading"               # each cycle an independent draw (or "run": see below)

[calibrate.measure.success]
event = "cycle"
field = "ok"                       # an outcome (`ok=true` from a fixture) counts as 1 or 0
compare = "mean"                   # conform judges the mean rather than the range
sampling = "reading"
```

- `stagehand calibrate` writes the module. For each measurement it gives how many readings count and from how many runs, their least, median, greatest and mean, how many were set aside and why (no such field, neither a number nor an outcome, beyond a limit), and the first ten set aside. Every reading set aside, with its run, kind, line, value and reason, goes to the `aside` list, one JSON object a line; that list never ships, so it may not lie inside `[mod] source` or anything `[package] extra` names. It prints the same counts, a line a measurement, and warns of one with no reading that counts: it gets its counts and no estimate. When no measurement has one, nothing is written but the list. The module records each run's SHA-256, so it is held to the exact traces it was made from, and it is replaced whole, never left half written. The runs are named as given, so they must lie inside the project.
- `--check` writes nothing, and exits 1 when the module is not what the runs give now (a run changed, added or removed, or the file edited by hand), and, when `aside` is set in `stagehand.toml`, when the list is not either; the default list under `.lab` is scratch evidence.
- `stagehand conform` holds each run out in turn and judges it against the others; `--holdout <dir>` instead judges one fresh run against all the configured ones. Each measurement must say what its readings are, since the chances rest on it:
  - `sampling = "run"`: the sessions are alike, and readings inside one may depend on each other (one coin flipped at the start and logged a hundred times is one draw). A run is judged by where its summary (its mean, its least and greatest, its share set aside) ranks among the sessions' own; the least chance a rank can give is 2 in the number of sessions (1 for the share set aside). So a decision takes hundreds of sessions: with `--holdout` and one measurement, 201 in all, or 401 when its limits add a test; leave-one-out can never decide.
  - `sampling = "reading"`: every reading is an independent draw from what the game does, inside a run and across runs. Then `chance` is the chance that a run of the same game puts at least as many readings beyond the training readings' least and greatest (`range`, the default; counted over every order of the readings, and ties make it smaller than it says), or parts the means at least as far when the readings are dealt between the runs at random (`mean`: counted exactly where that is affordable, from seeded deals where it is not, and from a variance-aware bound where neither fits, when `chance` is an upper bound rather than the chance itself). The deals' seed comes only from the test, the sizes and the number of deals, never from which reading sits in which run, so a judgment repeats exactly on the same inputs, at the cost of being a close approximation of the exact chance rather than exact. `aside_chance` asks the same of the share set aside, for a measurement with limits.

  A kind is `outside` when either chance is under its share of 1% (the tests of one judgment share it; a measurement without limits makes only the first), `consistent` when its test could have said outside and neither did, and `undecided` when no outcome could have been outside: too few sessions, or too few readings. Each row gives the `sampling` that judged it, the least chance each test could reach (`chance_floor`, `aside_chance_floor`), what it rests on (`n`, `aside`, `unreadable`, `trained_on`), the range or mean predicted (the pooled training readings') and observed, and how far the run went `under` the least and `over` the greatest. It is `no_prediction` when the other runs have no reading of it that counts, and `no_observation` when the held-out run has none with a number. The rows are printed as JSON, then a count of each verdict. It exits 1 when anything was outside or had no prediction, or when no row could be decided, and then says whether sessions or readings were too few. The module must be current, so what is judged is what ships, and runs with the same name or the same trace are refused, so a run is never judged against itself.

A mod with its own Rust lab reads its own traces instead. `stagehand::calibrate::Run::measure` takes a trace's bytes and the mod's extractor (readings from pairs of lines, or from a log of its own). `write_module` ships the same module with a check of its own, `write_aside_report` writes the full list where the lab keeps its evidence, and `judge` takes each kind's sampling unit. `compare` judges a held-out run against the mod's own model: its predictor gives each kind's interval, and anything beyond it is outside. How the model plays the game's moments is `stagehand replay`'s to say.

### Tuning

`stagehand tune` searches the constants a mod declares tunable for values its simulation scores better, and moves nothing else: the game's facts and the measured values stay as the game gives them, since moving them would make the model wrong in order to win in it. The constants live in one Lua file the mod opts in with a first line of `-- stagehand tune`, one `["key"] = number,` to a line inside a single `return { ... }` (comments after a value are kept):

```lua
-- stagehand tune
return {
    ["retry.gain"] = 1.5, -- how hard a retry pushes
    ["reach"] = 0.85,
}
```

```toml
[tune]
file = "sim/Tuned.lua"             # under one of [sim] roots, so the simulation requires it as the mod ships it
metric = "cost"                    # summed over the rounds; without one, passing rounds are counted
direction = "minimize"             # or "maximize" (the default)
train_rounds = 40                  # rounds per scenario every candidate plays, on the search's seed
validation_rounds = 20             # rounds no candidate trained on, for the final comparison
passes = 6                         # moves at most
margin = 1                         # the least gain that counts, in training and in validation
# round_gain_bound = 5             # for a metric: the most one held-out round's score can change

[tune.parameters."retry.gain"]
min = 0.5
max = 8
factor = 1.3                       # moved by this factor either way (over a positive range)

[tune.parameters.reach]
min = 0.5
max = 1.2
step = 0.05                        # moved by this step either way
```

- Each pass moves every declared constant one step either way, plays each candidate on the same training rounds, and keeps the one move that scores best, if it beats the current values by at least `margin` (ties lose). The rounds are seeded, so a candidate scores the same whichever worker plays it, and one already played on a block is not played again. The search stops when no move gains, or after `passes` moves; it says so when no candidate changed the score at all, which usually means the simulation does not read the file. Every round must give the metric: a round without it stops the search.
- Candidates are played through the mod's own code: a copy of the file with the candidate's values, at the same place in a folder `require` searches first. A file that a root searched earlier would shadow is refused, since the values written there could never be read, and so is another name for the tuned file (a link to it, or to its folder) under the roots, since the trials and the shipped file would differ. A trial cannot load modules from `.lab` or `.git` under a root. The values the steps reach are kept to twelve significant digits, so three steps of 0.1 from 1 write `1.3`.
- The training rounds start past every round the project's record judges (its rounds, its hunted rounds and the held-out rounds). The values found are then played against the starting ones on the held-out rounds, from round 0, which no candidate trained on. There they must beat the starting values by the margin in total, and beyond chance at 1%, each held-out round giving one paired gain (every scenario's together). With a pass count over one scenario that is the exact sign test. Over several scenarios, or for a metric with `round_gain_bound` (the most one round's score can change), it is a test that assumes nothing of the gains' shape but that bound, and a round beyond it fails the validation. For a metric without a bound it is a sign-flip test, which assumes the gains are symmetric about their centre: a candidate that usually gains a little and now and then loses much can pass it. Its deals are seeded from the test and the number of rounds alone, so a validation repeats exactly. At least seven held-out rounds are needed, and nine for the test that assumes no symmetry (checked after the first training trial, once the scenarios are known). A pass count over several scenarios needs more to show any gain: with every scenario gaining in every round, 9; with one extra pass a round over two scenarios, 15; over five, 33.
- Then runs of the record the baseline holds (its seed, its rounds and its hunted rounds) judge both: a candidate that raises in any round, fails a check of the run the starting values pass (a worker over its instruction limit, a hunted round not played), passes fewer rounds of any scenario, or loses a hunted round the starting values pass, is not taken.
- `--write` replaces only the moved literals, the file whole and at once, with its permissions kept, and only after all of that and only when neither `stagehand.toml`, the baseline nor the simulation's Lua changed during the search; without it the run is a preview. Unless `--seed` gives one, the search's seed comes from the project's seed, the file, `[tune]` and the simulation's Lua, so a changed range, file or model gets rounds no earlier search was judged on, and the same inputs repeat the same search. `--workers`, `--instructions`, `--trial-deadline <s>`, `--no-wait`, `--wait-max <s>`, `--profile` and `--game` work as they do for `sim`.

The file may not be the facts module, the fingerprints, the calibration module or the baseline. Each run prints what moved, the held-out result and the record's judgment, and writes `tune.jsonl` (the configuration and seed, every trial's score, every move, the validation, the record's judgment and the decision) and each trial's simulation evidence into `--evidence <dir>` (default `.lab/tune-<time>`). It exits 0 when the search finished, whether or not it took new values; 1 when it failed (a round that raised is named); 75 when the machine stopped a trial or a trial ran past its deadline; and 130 when it was interrupted. `stagehand::tune::run` gives a Rust lab the same search over its project's `[sim]`; a search over a lab's own evaluator is not built yet.

### Replay

`stagehand replay <session>` plays the moments a session recorded in the game again in the mod's own simulation, and sets what came of each in the simulation beside what came of it in the game over the same span, so a mod sees where its model is kinder or harsher than the game. A fixture writes a snapshot event when a moment starts and an outcome event when its span ends, both from the same source with the same `id` (fresh for each moment on that source), each with a `clock_ms` on the game's own clock (fractions of a millisecond are fine; a wall clock under `lab speed` would give spans that are not game time). The snapshot's other fields are the moment's state, and the outcome's are its metrics: a number, or an outcome (`hit=true` from a fixture) as 1 or 0. A fixture's event text carries numbers as numbers and `true` and `false` as booleans; whitespace in a value arrives as `_`, a text spelled like a number or a boolean cannot be told from one, a field named `kind`, `source`, `t_ms` or `since_ms` arrives as `field_` and its name, and nothing nested can be carried (a Rust lab passing its own `Capture` can carry any JSON). End each moment at a time fixed when it starts rather than by what happens in it, or its span tells the model the outcome. `[replay]` names the two events:

```toml
[replay]
snapshot = "store_open"            # the snapshot event's kind
outcome = "store_count"            # the outcome event's kind

[replay.metrics]
reserve = { better = "higher" }
waste = { better = "lower", tolerance = 0.5 }  # a difference this small still agrees
```

The simulation module (`[sim] module`) gives `replay(state, span_ms, round)`, which builds its world from the snapshot's state (a fresh table every round), plays `span_ms` of it and returns the round's metrics by the same names (a boolean as 1 or 0; anything else it returns is left out). Only the state and the span reach the model, never what the game did.

- Each moment plays `--rounds N` rounds (`[sim] rounds` by default), seeded as `sim` seeds them. For each moment and metric, each round is kinder than the game, harsher, or within the tolerance of it (a difference strictly beyond the tolerance counts): the row gives the share of rounds on each side, and its verdict is `kinder` or `harsher` only when every round was, `agrees` otherwise.
- `replay.md` and `replay.json` give each moment and metric (the span, the game's value, the model's least, mean and greatest, the shares and the verdict), how many agree, are kinder and are harsher, the moments still unfinished (a snapshot with no outcome), and the moments set aside with why: an event without a source or id, a clock missing, an outcome whose snapshot was never seen, an id used for two snapshots, two outcomes, no time between snapshot and outcome, an outcome without a number for a metric, a state Lua cannot hold, a round of the model that raised, or rounds that did not all play. The rest are judged all the same, unless the simulation's workers failed their check (a model that keeps state from one round to the next gives rounds that depend on the order they were played) or the machine stopped the run: then no moment is judged. The capture is kept as `capture.json`, and the simulation's own evidence under `simulation/` (its report counts the rounds played; the verdicts are replay's).
- `--seed`, `--workers`, `--instructions`, `--deadline <s>`, `--no-wait`, `--wait-max <s>` and `--profile` work as they do for `sim`; the record is not judged. It exits 0 when every finished moment's rounds played, 1 when the simulation failed (a round that raised) or no moment had finished, 75 when it did not run or the machine stopped it, and 130 when it was interrupted.

When a replay snapshot needs the game's exact 64-bit dice seed, keep `StagehandDice.seed()` as text. In a command's `Stagehand.observation`, use a field like `dice = StagehandDice.seed()`; the typed observation preserves the string. In an ordinary `Stagehand.event`, use `dice = "u64:" .. StagehandDice.seed()` and strip the prefix as text in the model. A bare decimal in an ordinary event is read as a number and can round two different seeds to the same value.

For comparisons across fixed ticks, record the requested rate separately from the achieved rate. Once the rate has settled, query `tick` without arguments at both ends of a measurement window and use the second reply's `achieved`; its `rate` is still the request. The reply that changes a rate measures the preceding interval, not the newly requested rate. The `clock-sample` world rate and `rounds.json` throughput measure different things.

A mod with another trace format builds a `stagehand::replay::Capture` itself and passes it to `stagehand::replay::run`. Not done yet: checking that the session ran the mod code being replayed, and judging, by chance, whether a model leans to one side across many moments.

## The machine's limits

The limits are the user's, kept in `machine.toml` in the user's own configuration folder, never in a repository: `~/.config/stagehand/machine.toml` on Linux, `~/Library/Application Support/stagehand/machine.toml` on macOS, `%APPDATA%\stagehand\machine.toml` on Windows, or the file `$STAGEHAND_MACHINE` names. Every key is optional. The defaults are made from the machine stagehand runs on, so they suit a small laptop and a large workstation alike: the memory lines are a quarter, an eighth and a twelfth of its memory (to a tenth of a GiB: 8, 4 and 2.7 on a 32 GiB machine; 16, 8 and 5.3 on 64 GiB), and runs keep to a quarter of the CPUs stagehand may use, the highest-numbered (away from CPU 0, where interrupts and your own programs tend to run), never fewer than two where there are two. Where whoever started stagehand kept it to some CPUs (`taskset`, a cgroup's cpuset, a Windows job), its runs keep to those too. `stagehand status` shows the machine it read, the limits in force, the time zone and where each window of the schedule begins and ends.

```toml
enforce = "auto"            # "auto": the strongest mechanism the platform has; "soft": the watchdog alone

[memory]                    # GiB available, as the OS reports it (Linux: MemAvailable)
# start_above_gib = 8       # a heavy run starts only above this (default: a quarter of the machine's memory)
# stop_below_gib = 4        # below this, everything the lab started is asked to end, then killed after grace_s (an eighth)
# kill_below_gib = 2.7      # below this, everything the lab started is killed at once (a twelfth)
# run_max_gib = 10          # the most one run's whole process tree may use (no cap by default)
on_low = "wait"             # a heavy run short of memory waits ("wait") or does not run ("fail")
poll_ms = 1000
grace_s = 20

[cpu]
cores = "quarter"           # CPUs every run is kept to: a share ("all", "half", "quarter") or a count (3, a number,
                            # not text: "3" is CPU number 3) of the highest-numbered, a share never fewer than two;
                            # or a list ("0,1", "2-5"). Only the CPUs stagehand may use count: a count past them is
                            # all of them, and a list must name one of them
nice = 19                   # Unix niceness; Windows: idle from 10, below normal from 1, normal at 0, above below 0

[locks]
heavy_slots = 1             # heavy runs at once, across every project on the machine
idle_s = 1800               # a game session with no request for this long gives up its slot when another project's
                            # run waits in line (stopped gently, reported STOPPED, never a failure); 0: never

# Times of day with limits of their own, in local time: each window sets any of heavy_slots, start_above_gib,
# stop_below_gib, kill_below_gib, run_max_gib, grace_s, cores and nice over the machine's own while it lasts. A window
# may cross midnight; windows may not overlap.
# [[schedule]]
# from = "01:00"
# to = "09:00"
# heavy_slots = 2
# cores = "half"
# stop_below_gib = 4
# kill_below_gib = 3

# Named profiles: limits for one kind of run, each over the machine's own, chosen with `hold --profile <name>`.
# They live in this file only, so only the user can loosen the machine's limits, and only for the runs they name.
# [profiles.soak]
# start_above_gib = 6
# stop_below_gib = 3
# kill_below_gib = 3
# run_max_gib = 2           # also grace_s, cores and nice
```

The limits a run is held to are laid in order: the machine's (the file's, or the defaults), then the window of the time, then the profile the run asked for, so where a window and a profile both set a key the profile wins.

- **Starting.** A heavy run waits for a slot and memory by the limits of the moment it is let in (read under a short admission lock, so a window opening or closing meanwhile is seen), so a run queued in the evening starts in the night window when two slots open. It starts only while fewer runs hold slots than those limits allow, counting every run still going, so a night run that outlives its window keeps the day to one run at a time until it ends. A game session also waits for its forecast JVM heaps to fit above the stop line (which may ask for more than `start_above_gib`); `hold --needs-gib <GiB>` asks the same for any run, a game pair a lab starts itself, say. A run that could never fit, at any time of day, says so at once instead of waiting. A stagehand stopped while being admitted (Ctrl-Z) holds the others up for two seconds at most each try.
- **Multiple games.** Even with several heavy slots configured, only one game session starts up at a time across the shared lock folder. Its startup turn ends once the server (if any) and every requested client are ready, or startup fails; a ready game keeps its ordinary slot. The next game must still pass a fresh memory check. Readiness is not a claim that the first game's heap or native allocations have reached their peak. More slots do not partition CPUs or reserve RAM across games: runs on the same profile may share a CPU set, and each gets its own limits. Keep the default one slot until the intended games have been measured together; ordinary `hold` jobs, including `--needs-gib`, do not take the startup turn.
- **Running.** A run keeps the CPUs, priority, cap and grace of the minute it was let in. The memory lines it is stopped at follow the clock: a night run still going in the morning is held to the day's lines, and asked to end, gently, if memory is already below them; only memory falling below the kill line in force when that stop began kills it before its grace is out.
- **Waiting.** A slot is held only while its run runs: waiting takes nothing but a place in line (below).
- **The clock.** Windows follow the wall clock of the machine's own time zone, `/etc/localtime` on Unix, whatever `TZ` a run is started with, so every run sharing the machine's lock counts slots by the same hour. A zone file that is there but cannot be read applies no window rather than a run's own `TZ`. Where there is no such file (some containers) and on Windows, each run reads the zone its platform gives it, `TZ` included, so runs sharing a lock there should share a zone; labs in containers sharing a lock folder should share one zone file. On the days the clocks change, a window may last an hour more or less: one inside the skipped hour is skipped, and one inside the repeated hour may open twice. On Windows the zone is read without the "adjust for daylight saving time automatically" setting. Where the time zone cannot be read, no window applies (the machine's own limits do), and `status` says why.
- **Checking.** Every combination is checked when the file is read: the machine's own limits (in force whenever the time zone cannot be read), each window and each profile, alone or together, must keep `kill_below_gib <= stop_below_gib <= start_above_gib`, and must name CPUs stagehand may use. A window that lowers one line may need to lower the next too, as the night above does for the kill line.
- **Windows.** A gentle stop ends a run's job at once there: Windows has no request to end a console program's whole tree, so the grace applies only on Linux and macOS.

How firmly each platform holds the limits:

| Platform | Memory cap | CPUs and priority | A run's whole tree |
|---|---|---|---|
| Linux with a systemd user manager | the kernel: a transient scope with `MemoryMax` (a margin above `run_max_gib`) and no swap, plus the watchdog | `sched_setaffinity`, `setpriority` | its own process group, ended with the lab (`PR_SET_PDEATHSIG`) |
| Linux without systemd | the watchdog | `sched_setaffinity`, `setpriority` | its own process group |
| macOS | the watchdog | priority only (macOS has no affinity) | its own process group |
| Windows | the kernel: a job object with a memory limit (a margin above `run_max_gib`), plus the watchdog | the job's CPU affinity at idle priority | the job, killed when the run ends or the lab dies |

### Waiting in line

Every heavy run takes a place in line, a ticket in the lock folder that it holds while it waits, so a run that dies, however it dies, leaves the line by itself. It is let in by one step under a short admission lock, which takes a slot only when its project is not paused, a slot is free, no run ahead of it in turn could take that slot first, and memory is above its gate.

- **Turns.** Runs take turns by project. A project's place is the later of its last turn and when it began waiting, counted on one ordinal that only admission moves: a project that began waiting long ago goes before one that began just now, and one just served goes behind the others. Each project's own runs go in the order they came. So one project that queues a pile of runs cannot crowd out the others: with four runs of one project waiting before one each of two others, the order is one of the four, then the other two projects, then the rest of the four.
- **Who stands in the way.** Only a run ahead that could start now holds a later one back, judged by its gate under the limits of that moment (its own profile and need): one waiting for more memory than there is, or one that has stopped trying (stopped with Ctrl-Z, or hung, for ten seconds by the wall clock), keeps its place but lets the next go, and takes no turn from its project. A run that could never fit at all says so at once, and a run is never let in after its `--wait-max`.
- **The admission lock** is held for milliseconds at a time. A stagehand stopped while it holds it holds every other up until it is continued or ended; the others say so, naming its pid.
- **Projects.** A project is a repository, as git's common directory names it: all its worktrees are one project, and a submodule is a project of its own. A folder outside any repository is a project of its own, or belongs to the repository above it (a home folder kept as one, say).

- **Pausing.** `stagehand pause` in a project (or `--project <dir>`) keeps that project's waiting runs in line but passes over them, and makes its new heavy runs wait as well, until `stagehand resume`. Nothing running is stopped. A lab that stops working for a while pauses its project, and the others go first meanwhile.
- **Idle sessions.** A game session (`stagehand session`) that has had no request for `locks.idle_s` (30 minutes by default, counted from when its last request was done) gives up its slot when that frees one for another project: every slot is held, no other session is giving one up already, and the first run in turn that could start then (counting the memory the session gives back) is another project's. It closes first, so a request sent from then on is refused at once instead of timing out, while one that came before is served (and the session stays). It says `STOPPED (idle: ...)` and exits 75, never a failure. A run under `hold` is never judged idle: only a session knows when it is used.
- **One protocol.** Upgrade all launchers sharing a lock folder together. A reader that predates the startup gate can read new tickets but cannot enforce that gate. A session waiting to start now writes `blocked="line"` and `session_boot=true`. This build can also read the short-lived `"starting"` spelling that prevented older readers from reading the whole line. If an old CLI reports an unknown variant, use the updated CLI for status and new requests. Let the existing holders finish and leave the lock folder intact. Other tools share the machine through `stagehand hold`.

`status` lists the line in the order it will be served (marking a run that needs more memory than there is, or has stopped trying), the paused projects' runs apart, and the paused projects, and says whether a heavy run of the current folder's project would be let in now, all from one look under the admission lock.

The lock is the operating system's own (`flock` on Unix, `LockFileEx` on Windows), so a holder that dies releases it. It lives in `$XDG_RUNTIME_DIR/stagehand` on Linux, the temporary folder on macOS, and `%LOCALAPPDATA%\stagehand\run` on Windows, or in `$STAGEHAND_RUN_DIR`. stagehand only ever stops processes it started itself, and it never accepts the game's terms.

## Developing

Build and test on a few CPUs at low priority, as the lab itself keeps to them; on Linux, for instance:

```sh
taskset -c 0,1 nice -n 19 cargo test -j 2 -- --test-threads 2
```

The tests rehearse what they would otherwise read from the machine, so they never depend on or press on it: `$STAGEHAND_AVAILABLE_FILE` holds the GiB available, `$STAGEHAND_CLOCK_FILE` the time of day as `HH:MM`, `$STAGEHAND_ZONE_FILE` a zone file standing in for `/etc/localtime`, and `$STAGEHAND_MACHINE_GIB` and `$STAGEHAND_MACHINE_CPUS` stand in for the machine the defaults are made from. See [AGENTS.md](AGENTS.md) for the project's rules.

## License

MIT
