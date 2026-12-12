# Running a mod in Build 42

Use a Linux checkout with Rust, an installed game, its bundled Java 25 or newer, and a loadable OSMesa (the system library or Steam Linux Runtime 4). The user must already have accepted the terms in their own game. Stagehand reads that entry and launches the bundled game without Steam, sound or a desktop display. It creates separate disposable homes, saves, mods and control files in each new evidence directory. Only use mods and Lua you trust. A private game cache is no sandbox for code.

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
