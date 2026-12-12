# Build 42.22.2 measurements on Arch Linux

These are local observations from December 11, 2026. Follow [Running a mod in Build 42](native-lab.md) for the commands, setup and meanings of the events. Use new evidence directories on every run. The portable tests do not run these scenarios.

## What ran

The game was Build 42.22.2 (`3d39148846`), with `projectzomboid.jar` SHA-256 `3c4a7c5f149d784758c6fb5f8fa85f3a21d572e38bc081400e89035f8120d287`. The process was the installed game's bundled Java 25.0.5. The no-display launches used GLFW's null platform and loaded Steam Linux Runtime 4's OSMesa from build `4.0.20261110.268882`. Both display environment variables were unset. The renderer still processed the world. We did not select a mode that skips drawing the world.

The optimized executable and the separate local Cargo install used for the four MealJournal batches had SHA-256 `6b286420cff3c5355ef5610c4d02fd09a473740291de3a8d6f25de26d2662476`. The build with the queue compatibility fix and explicit Lua deadline warning used for the accelerated run and server trial had SHA-256 `bbd112c337f3b325b650a79c314706fcaa7421c8acc76986b23ee1ed7cba0b4f`. The subsequent build that keeps waiting for late workers in strict mode had SHA-256 `95478901b8d65f6cd4eeb285b7212b679724e3711dacb654559c90626588e941`. JDK 27.0.1.1 rebuilt the embedded Java 25 classes byte for byte. The timed batches used disposable directories on tmpfs. All game processes shared two logical CPUs at nice 19. The machine had 62.7 GiB of memory and other work running. Timing on another host or storage device can differ considerably.

Memory is the Linux process leader's resident high-water mark through the last poll. CPU is the busiest measured interval, approximately one second, in occupied cores. The two-slot experiment kept the same CPU affinity, priorities and memory gates. It used a private copy of the machine configuration. The original file's hash matched before and after.

## Wall clock and fixed steps

The first no-display wall-clock control used the original handoff scenario on disk. A live survivor remained on the resident square through 139 observed updates. The calendar advanced 47.6463 seconds in 3.011 wall seconds, or 15.8241 world seconds per wall second. The largest sampled physics delta was 0.08333 seconds. For fixed steps the frame period was 0.016666666 seconds.

The strict accelerated run of the `bbd112c3` build took 229.69 seconds to reach readiness and peaked at 4.27 GiB and 1.97 cores. Startup overlapped another project. All 32 checks passed. The wall times below cover the measured actions only.

| Activity | Observed outcome | Wall time | Observed rate |
|---|---|---:|---:|
| Growing hour | 3,626.56 world seconds, 68 update callbacks, six ten-minute events, one farming hour, one cabbage stage, +0.03342 hunger, +0.041975 days of apple age and newly rotten | 0.5322 s | 6,813.9 world s/s |
| Sleep | 2.0093 game hours, 218 sleeping callbacks, fatigue fell by 0.3091, automatic wake | 4.179 s | 1,731.0 world s/s |
| First injury | 6.489 tiles closed to 0.483, 0.19455 health lost, 549 fixed frames and 550 callbacks, maximum physics step 0.016666666 s | 5.706 s | 1.604× real-time frames |

The day-length change was confined to the growing hour. Its largest measured calendar step was 53.332 seconds. The measured hour exceeded 1,000 world seconds per wall second, but grew only about 431 times as fast as the first ordinary control. A rate of 1,000 times the ordinary calendar is a different, higher bar. These short, deliberately prepared crossings do not establish multi-day fidelity.

With world drawing retained, successive five-second samples requesting 1×, 4× and 8× achieved 0.42×, 1.36× and 1.18× in fixed frames. Three uncapped ten-second samples reached 2.31×, 3.70× and 3.06×. The final three five-second samples reached 3.16×, 3.15× and 2.32×. This measures a busy machine warming up. Increasing the requested rate to 8× did not make it deliver 8×. The run did not reproduce the earlier 7.6–10× estimate.

An earlier accelerated attempt recorded a five-second world-streamer bypass during loading. A paced attempt recorded a stalled-clock worker release. Both had passing game assertions. Both failed the final strict verdict and were excluded. Two early idle-only clock pilots missed their absolute target at 549 and 354 world seconds per wall second and restored day length. The measured subsystem trials use the separate scripted day-length change in the walkthrough.

A later wall-clock replay under extreme contention also passed its residency and clock assertions but took 1,364.64 s to load. There were only four updates and 5.328 game seconds in 4.134 wall seconds (1.289 world s/s), with swapping observed. Its 3.31 GiB peak RSS and 0.89 peak cores understate the resources needed for smooth play. Using that slow control as a denominator would artificially inflate apparent acceleration. The comparison above uses the faster ordinary control. A concurrent fixed-step attempt was stopped after a worker bypass made it unusable. The subsequent `95478901` build waited for that worker during a real load. A different stalled-clock fallback fired after player readiness at frame four, so this attempt was stopped as well.

The final strict-mode change (local optimized executable SHA-256 `1d6b93073cd15162d0529346ad60548c29e09db2d470a8fd372a7d1f35d4cee9`) holds timed waits and deferred wakes on game time after the first player update. In a separate JDK test a four-second stall could not wake a worker before the next frame, and a frame waited for a worker busy for 7.5 seconds. The test exercises the actual agent classes without a game. The earlier passing measurements above apply to their stated binaries. There is no clean paired one-hour `--tick 1` control in these results, and the separate paced 1,000-target example has no accepted measurement here.

### Rerun with both strict worker checks

The final source also passed all 32 checks in the accelerated suite with a debug CLI (SHA-256 `2577656745b8b3db6920acdd6d284982625740083495308c499e44fc5892a911`) driving the same installed game and rebuilt agent. No worker bypass or post-readiness game error was recorded. A local test suite ran concurrently. Readiness took 692.96 s and the game peaked at 4.22 GiB and 1.78 occupied cores. This replay demonstrates the cost of contention. Its rates should not be attributed to the strict-mode change or the CLI build profile in isolation.

| Activity | Final-source observation | Wall time | Observed rate |
|---|---|---:|---:|
| Growing hour | 3,626.56 world seconds, six ten-minute events, one farming hour and growth stage, +0.03414 hunger, +0.041975 days of apple age and newly rotten | 6.318 s | 574.0 world s/s |
| Sleep | 2.0093 hours, 217 sleeping callbacks, fatigue fell by 0.3257 | 28.712 s | 251.9 world s/s |
| First injury | 6.339 tiles to 0.490, 0.65628 health lost, 546 frames and 547 callbacks, maximum physics step 0.016666666 s | 38.250 s | 0.238× real-time frames |

The final replay confirmed the state changes. It missed both 1,000 world seconds per wall second and faster-than-real-time contact. The faster measurements above are from the earlier identified executable.

## Empty server

All 22 report checks passed with zero clients. The server became ready in 526.81 s and peaked at 2.02 GiB and 1.54 cores. The scenario confirmed that the second location was initially absent, focused (10700, 10652, 0), then streamed (11699, 6901, 0). Each actor was verified on a subsequent update. The following evidence comes from the live server's `director-state` observations and independent Lua reads.

| Actor | Source update and location | Destination update and location | Independent check |
|---|---|---|---|
| Zombie | 271 at (11699, 6901) | 275 at (11701, 6901) | One zombie on the destination square |
| Hen | 280 at (11699, 6901) | 282 at (11697, 6901) | One animal, living Rhode Island hen |
| Human NPC | 289 at (11699, 6901) | 293 at (11699, 6903) | Same ID, increased survival time, no local player or connection, absent from origin, released after refocus |

There were no error events after readiness. These are placements on loaded, free ground-floor squares. The bridge accepts other coordinates, but this trial does not establish every floor, pathfinding to a destination, or autonomous survivor behavior.

## MealJournal

Each case used a real timed eating action. The setup rejected leftover apples, checked hunger near 0.5 and observed a zero journal count. The verdict required the specific item to disappear, a hunger drop and exactly one meal in the mod. The item IDs were unique within each 32-case session. The four sessions below all passed their final worker checks. All 128 actions took 289–290 fixed frames and 290–291 Lua updates. The highest sampled physics step was 0.016666666 seconds. Ending hunger ranged from 0.3403848 to 0.3404229. The east and west worlds had different observed seeds and save names. Each seed reproduced its save name in its own independent directory.

| Schedule | World | Ready (s) | Total (s) | Passed | Median action (s) | Action range (s) | Peak GiB | Peak cores |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| Serial | east | 207.32 | 389.72 | 32 | 4.831 | 4.815–6.644 | 4.34 | 1.99 |
| Serial | west | 230.38 | 416.15 | 32 | 4.819 | 4.802–7.608 | 4.35 | 1.98 |
| Overlap | east | 156.67 | 349.55 | 32 | 4.827 | 4.773–9.080 | 4.20 | 1.96 |
| Overlap | west | 300.04 | 483.30 | 32 | 4.833 | 4.815–7.187 | 4.14 | 1.93 |

The two serial sessions took 215.047 and 238.899 seconds from session start to the first verified meal. Stopping there would have yielded at most 15.86 first meals per hour even before paying for shutdown. The remaining 62 meals took 346.274 seconds from the first to last observation across both sessions. This comparison uses the measured first round from each load. It does not measure two separate cold teardowns.

The overlapping pair ran first. Its 64 cases took 641.979 s from invocation through teardown, or **358.9 passed rounds/hour**. The same 64 cases back to back took 806.826 s, or **285.6/hour**. That is a 25.7% throughput gain in one comparison. Variable load and startup costs limit how much it predicts about other runs.

For 189.271 s the second game loaded while the first was playing. The second game reached readiness after the first had closed. Matching 187 pairs of process observations at most 500 ms apart gave a maximum of 7.04 GiB combined sampled RSS and approximately two occupied cores. These are estimates from asynchronous polls. The intervals can straddle one another and the kernel accounts CPU in whole clock ticks.

The four MealJournal logs contained the same 12 startup error lines as the ordinary no-display control, including font texture, item definition and map diagnostics. No new error event appeared after readiness in any of the four runs.

To cross-check the results after running the [two schedules](native-lab.md#run-independent-worlds), use this extra check in a Bash subshell with jq. Compare the two save names across seeds and inspect the final checks in each run's `report.json` as well.

```bash
(
for lane in east west; do
  for schedule in serial pair; do
    run=.lab/$schedule/$lane
    jq -e '.throughput_available and .passed_rounds == 32 and .passed_resets == 32' "$run/rounds.json" || exit 1
    jq -es --arg lane "$lane" '
      [.[] | select(.kind=="journal-ready" or .kind=="meal-result")] as $events |
      [$events[] | select(.kind=="journal-ready")] as $resets |
      [$events[] | select(.kind=="meal-result")] as $results |
      if ($events|length)==64 and ($resets|map(.item_id)|unique|length)==32
        and ($resets|map(.world)|unique|length)==1
        and all($resets[]; .seed==$lane and .meals==0 and (.item_id|type)=="number" and (.world|type)=="string")
        and all($results[]; .meals==1 and .hunger>=0 and .hunger<0.49 and .physics_max>0
          and .physics_max<=0.016668 and .frames>0 and ((.frames-.ticks)|fabs)<=1)
        and all(range(32); $events[2*.].kind=="journal-ready" and $events[2*.+1].kind=="meal-result")
      then {lane:$lane, save:($resets|map(.world)|unique), actions:($results|length),
        min_frames:($results|map(.frames)|min), max_frames:($results|map(.frames)|max)}
      else error("missing, mixed or unexpected observations") end
    ' "$run/events.jsonl" || exit 1
  done
done
)
```
