# Build 42.22.2 measurements on Arch Linux

These are local observations from December 11, 2026. Follow [Running a mod in Build 42](native-lab.md) for the commands, setup and meanings of the events. Use new evidence directories on every run. The portable tests do not run these scenarios.

## What ran

The game was Build 42.22.2 (`3d39148846`), with `projectzomboid.jar` SHA-256 `3c4a7c5f149d784758c6fb5f8fa85f3a21d572e38bc081400e89035f8120d287`. The process was the installed game's bundled Java 25.0.5. The no-display launches used GLFW's null platform and loaded Steam Linux Runtime 4's OSMesa from build `4.0.20261110.268882`. Both display environment variables were unset. The renderer still processed the world. We did not select a mode that skips drawing the world.

The optimized executable and the separate local Cargo install had the same SHA-256, `6b286420cff3c5355ef5610c4d02fd09a473740291de3a8d6f25de26d2662476`. JDK 27.0.1.1 rebuilt the embedded Java 25 classes byte for byte. Sessions used disposable directories on tmpfs. All game processes shared two logical CPUs at nice 19. The machine had 62.7 GiB of memory and other work running. Timing on another host or storage device can differ considerably.

Memory is the Linux process leader's resident high-water mark through the last poll. CPU is the busiest measured interval, approximately one second, in occupied cores. The two-slot experiment kept the same CPU affinity, priorities and memory gates. It used a private copy of the machine configuration. The original file's hash matched before and after.

## MealJournal

Each case used a real timed eating action. The setup rejected leftover apples, checked hunger near 0.5 and observed a zero journal count. The verdict required the specific item to disappear, a hunger drop and exactly one meal in the mod. The item IDs were unique within each 32-case session. The four sessions below all passed their final worker checks. All 128 actions took 289–290 fixed frames and 290–291 Lua updates. The highest sampled physics step was 0.016666666 seconds. Ending hunger ranged from 0.3403848 to 0.3404229. The east and west worlds had different observed seeds and save names. Each seed reproduced its save name in its own independent directory.

| Schedule | World | Ready (s) | Total (s) | Passed | Median action (s) | Action range (s) | Peak GiB | Peak cores |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| Serial | east | 207.32 | 389.72 | 32 | 4.831 | 4.815–6.644 | 4.34 | 1.99 |
| Serial | west | 230.38 | 416.15 | 32 | 4.819 | 4.802–7.608 | 4.35 | 1.98 |
| Overlap | east | 156.67 | 349.55 | 32 | 4.827 | 4.773–9.080 | 4.20 | 1.96 |
| Overlap | west | 300.04 | 483.30 | 32 | 4.833 | 4.815–7.187 | 4.14 | 1.93 |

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
