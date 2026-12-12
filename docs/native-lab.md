# Running a mod in Build 42

Use a Linux checkout with Rust, an installed game, its bundled Java 25 or newer, and a loadable OSMesa (the system library or Steam Linux Runtime 4). The user must already have accepted the terms in their own game. Stagehand reads that entry and launches the bundled game without Steam, sound or a desktop display. It creates separate disposable homes, saves, mods and control files in each new evidence directory. Only use mods and Lua you trust. A private game cache is no sandbox for code.

**Check sound-dependent actions separately.** Stagehand launches clients with `-nosound`. In the tested Build 42.22.2 jar, `CharacterSoundEmitter` exposes `playSound(String, boolean)` and `DummyCharacterSoundEmitter` lacks that overload. A [reported Lifestyle failure](https://github.com/DevGuyRash/stagehand/issues/78) interrupted item creation after work had already started. Inspect the logs for sound or Lua errors and check the final item, XP or state your action should produce. A working progress bar cannot establish completion. The lab has no verified normal-audio comparison.

Run from the repository root. A local install keeps this build separate from any existing Stagehand on your PATH. If discovery finds multiple copies of the game, export `PZ_GAME_DIR` pointing at the directory with `projectzomboid.jar`.

```sh
umask 077
cargo install --locked -j 2 --path crates/stagehand-cli --root .lab/tools
export PATH="$PWD/.lab/tools/bin:$PATH"
stagehand status
stagehand scenario --no-wait --attempts 1 --single-player --no-display --tick wall \
  --evidence .lab/ordinary docs/scenarios/normal-solo.toml
```

Use a fresh directory for every invocation. Exit 75 means the run could not complete, including when the machine has no room. Check `report.md` and `report.json` for step verdicts, `events.jsonl` for the underlying readings, and the raw client or server logs for engine diagnostics. Inspect failed starts in sibling directories ending in `.failed-N`. Keep evidence private. It can contain mod source, game data and disposable account details.

See the [measured Arch results](native-results.md) for the tested build, resource observations and limits of the comparison.

## A mod test from setup to verification

[MealJournal](examples/MealJournal) is an ordinary client mod. On each player update it counts drops in hunger greater than 0.01. It has no Stagehand dependency. The [setup](scenarios/meal-reset.toml) clears resident zombies in the disposable world, refuses leftover apples or an active action, resets the mod, gives the player one apple and checks the inventory, hunger and journal. The [case](scenarios/meal.toml) queues the game's own eating action and checks that the actual item disappeared, hunger decreased and the journal recorded exactly one meal. Omit the mod to see the setup refuse to proceed.

```sh
stagehand scenario --single-player --no-display --attempts 1 --tick 1 --require-lockstep --seed east --dice 40269 \
  --mod docs/examples/MealJournal --evidence .lab/cold --fresh-rounds 2 \
  docs/scenarios/meal-reset.toml docs/scenarios/meal.toml

stagehand scenario --single-player --no-display --attempts 1 --tick 1 --require-lockstep --seed east --dice 40269 \
  --mod docs/examples/MealJournal --evidence .lab/warm --reset docs/scenarios/meal-reset.toml \
  docs/scenarios/meal.toml docs/scenarios/meal.toml

stagehand log --evidence .lab/warm --json --kind meal-result
cat .lab/warm/rounds.json
```

Repeat with `--tick max` and fresh evidence paths to measure acceleration. Count only measured passing rounds. Divide that count by total elapsed hours including admission, startup, resets, failed cases and shutdown. Check `throughput_available` before using the rate. Reuse covers the variables the setup restores and checks. World age, nutrition, other mods' state and the rest of the save continue to evolve. Use fresh rounds whenever those differences matter.

For your own mod, supply a directory with `42/mod.info` and the usual versioned or common Lua files. Put your scenario outside the mod. Use `send` to initiate an action, then read the actual state in game. A fixture can call `Stagehand.observation` with the command sequence and a field measured at completion. Use `then_event` for that exact command. Keep mod-specific setup and expected values beside your mod.

## Resource measurements

Each Linux `process-sample` event refers to one owned process leader identified by PID and kernel start time. Match the PID to the `spawn` event. RSS and the kernel's high-water mark are in KiB through the last successful poll. CPU seconds include only the leader process's user and kernel time across all its threads. Divide by the actual interval for mean occupied cores during that interval. The first reading has no interval. A wrapper can have children whose memory is separate. Per-process peaks cannot be added to infer peak simultaneous use.

```sh
jq -s '[.[] | select(.kind=="process-sample")] | group_by([.pid,.start]) | map({
  pid: .[0].pid, polls: length, peak_MiB: (map(.peak_rss_kib)|max/1024),
  peak_interval_cores: (map(select(.interval_s>0)|.cpu_s/.interval_s)|max)
})' .lab/warm/events.jsonl
```

## Measure time and game behavior separately

These examples need the stock Build 42.22.2 sandbox and default start. Use an ordinary wall-clock run first. A fixed clock paced at one game second per wall second supplies a second control so frame comparisons use the same 1/60 s physics step. The game calendar normally runs many world seconds per wall second. A ratio to that baseline and an absolute rate in world seconds per wall second have different units.

```sh
stagehand scenario --single-player --no-display --attempts 1 --seed stagehand --dice 40269 \
  --require-lockstep --tick 1 --evidence .lab/paced \
  docs/scenarios/calendar.toml docs/scenarios/hour-1.toml docs/scenarios/sleep.toml docs/scenarios/contact.toml

stagehand scenario --single-player --no-display --attempts 1 --seed stagehand --dice 40269 \
  --require-lockstep --tick 1 --evidence .lab/thousand \
  docs/scenarios/calendar.toml docs/scenarios/hour-1000.toml

stagehand scenario --single-player --no-display --attempts 1 --seed stagehand --dice 40269 \
  --require-lockstep --tick max --evidence .lab/fast docs/scenarios/rates.toml \
  docs/scenarios/calendar.toml docs/scenarios/hour-200.toml docs/scenarios/sleep.toml docs/scenarios/contact.toml

stagehand log --evidence .lab/fast --json --kind clock-sample --kind growing-hour --kind sleep-result --kind contact-result
```

- [Rates](scenarios/rates.toml) keeps world drawing enabled. Divide fixed frames by 60 and by wall seconds to get the achieved frame rate relative to real time. Use the three 10-second uncapped windows to see warm-up, then compare the last three five-second windows with the paced ones and check for a plateau. A passing command by itself sets no performance floor.
- [Calendar](scenarios/calendar.toml) plants a cabbage due to grow at the next farming hour. It places a real apple 0.02 days (28.8 game minutes) short of spoiling into the inventory, then takes it out after an hour. Build 42 updates a food's age on container transitions. The test expects one growth stage, six ten-minute callbacks, hunger gain and spoilage after about 1/24 day of aging. These are controlled boundary crossings. They do not establish long-term yield or nutrition. The accelerated cases temporarily shorten the day from 90 minutes to 1.44 or 0.45 minutes. The command restores the original value before answering and refuses observed world steps of 59 seconds or more. Discard the world on timeout. These are differences between Lua readings, with limited resolution, so they cannot certify an internal engine cap. Only the fixture's own disposable game should use this experiment.
- [The 1,000 target](scenarios/hour-1000.toml) measures three successive ten-second baseline windows, then uses a paced tick and 62.5 times the default 16 world seconds per second. Report the measured rate from the event, including misses. The scenario verdict checks game behavior. The faster experiment combines 200-fold day compression with unpaced fixed frames. Neither case uses the separate idle-only `clock-pilot` command.
- [Sleep](scenarios/sleep.toml) uses the game's sleep state and automatic wake time. It records actual sleeping updates, fatigue recovered and elapsed hours. The game applies its own sleep acceleration.
- [Contact](scenarios/contact.toml) ends on observed health loss with a zombie that has closed the distance. It tracks elapsed frames, tick callbacks, closest approach and maximum physics step with the usual day length. Do this last because an injury affects later tests. The timing can vary even with the same seed.
- Inspect the final lockstep verdict. At a frame boundary a strict session reports a late worker after five seconds and continues waiting for the worker. After the first player update a stalled frame also holds back workers. A session or step that times out still fails. Reject results on a bypass, a console gap or an incomplete run. The `clock-limit` warning applies even if this verdict passes. A mod checking `getTimestampMs()` repeatedly within one frame sees a constant value. Its time budget may never trigger a yield. Repeat these cases under `--tick wall` to exercise those deadlines.

## Run independent worlds

Where `stagehand status` reports multiple heavy slots and memory allows, start separate commands in separate evidence directories. The session owner serializes startup and releases the startup lock at readiness. Each instance retains its heavy slot until teardown. A second command that ran entirely after the first gives no evidence of concurrency.

For the MealJournal comparison use the following Bash function and two different output roots. For the parallel trial, check that two slots are available first. Keep the same CPU, memory and priority settings for both tests.

```bash
meal_lane() {
  local root=$1 lane=$2 dice=$3
  local cases=()
  for ((i=0; i<32; i++)); do cases+=(docs/scenarios/meal.toml); done
  stagehand scenario --single-player --no-display --attempts 1 --no-wait \
    --seed "$lane" --dice "$dice" --tick 1 --require-lockstep \
    --mod docs/examples/MealJournal --evidence "$root/$lane" \
    --reset docs/scenarios/meal-reset.toml "${cases[@]}" >"$root/$lane.log" 2>&1
}
mkdir .lab/serial .lab/pair
time (meal_lane .lab/serial east 40269 && meal_lane .lab/serial west 40319)
time (
  meal_lane .lab/pair east 40269 &
  first=$!
  while kill -0 "$first" 2>/dev/null && ! grep -qs '"kind":"session-ready"' .lab/pair/east/events.jsonl; do sleep 0.5; done
  second=75
  if kill -0 "$first" 2>/dev/null; then
    meal_lane .lab/pair west 40319
    second=$?
  fi
  wait "$first" && test "$second" = 0
)
```

Require all four commands to pass. Inspect each `rounds.json`, the observed seeds, world names and fresh item IDs in `journal-ready`, the distinct cache paths and process IDs and the `session-ready` and `session-end` timestamps. Check for exactly 32 alternating zero-entry resets and one-entry results per lane. Divide 64 by each pair's total elapsed hours, including queue time. Do not sum per-lane rates. Two processes can overlap during loading without overlapping during play. The separate [fresh-rounds example](scenarios/fresh-rounds-sp.toml) deliberately dirties inventory, Lua state and dice to detect reuse across fresh games.

## Playerless control

```sh
stagehand scenario --clients 0 --director --attempts 1 --evidence .lab/director docs/scenarios/director.toml
```

The optional server bridge checks the Build 42.22.2 ServerMap, GameServer, IsoGameCharacter and IsoPlayer fingerprints before exposing streaming and character operations. No client or player is required. Use a dedicated disposable world. The scenario first checks there are no connected players, moves between distant parts of the map and reads the tiles back from the server. For interactive use start `stagehand session --clients 0 --director --evidence .lab/control` and in another terminal use `stagehand send --evidence .lab/control server` followed by one of these commands.

| Command | Evidence |
|---|---|
| `focus 11699 6901 0` | Renews one area through the server's own chunk loader and waits for the exact square. A new focus forgets the old handles. |
| `cast walker zombie 11699 6901 0` | A named zombie present in the square's moving objects on a subsequent update. |
| `cast bird animal 11697 6901 0 hen rhodeisland` | A stock animal using the game's species and breed definitions. |
| `cast visitor survivor 11699 6903 0` | A native IsoPlayer in NPC mode with no connection, account or local slot. The tile's players count includes this NPC. The online list stays empty. |
| `direct walker 11701 6901 0` | Relocation of the same actor to a free resident tile, with presence at the destination and absence at the origin. |
| `observe-square 11701 6901 0` | Independent read of the current tile contents. Actors can move after the observation. |

Use `stagehand stop --evidence .lab/control` when finished. Direction here means explicit placement. It does not implement a survivor AI or guarantee that an actor can walk a path. Focusing a missing or unloaded square does not turn it into an empty tile. Treat any failure after mutation as an uncertain world and start fresh.
