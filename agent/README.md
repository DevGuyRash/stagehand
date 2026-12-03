# stagehand's lab-only Java agent

A Java agent loaded into stagehand's disposable lab games with `-javaagent`. It is never shipped with a mod and never put into the user's own game. It fits the stock game to the lab where the game's own Lua cannot reach:

- **A fixed tick** (`clock=fixed`): every pass of the game thread's loop is one frame of exactly one step of game time (1/60 s), whatever the frame cost, and the lab sets how many game seconds pass per wall second (`rate`, 0 for as fast as the machine allows, else 0.05 to 10000). The game's frame timing (`FPSTracking` and the game thread's loop in `GameWindow`) reads the lab's clock instead of the wall clock, the loop runs one frame a pass, and `PerformanceSettings.getLockFPS()` answers 60, so each frame's step stays the same at any speed. The game's gameplay reads of `System.currentTimeMillis()` (the packages `Agent.GAMEPLAY` names, on every thread) and Lua's `getTimestamp`, `getTimestampMs` and `getTimeInMillis` read game time. The game's worker threads (paths, chunks, lighting) still run on the wall clock. Every change to the frame timing is checked against the code it expects first; code that is not as expected is left as the game has it, the fixed clock is turned off, and the console says `STAGEHAND agent refused`, which ends a stagehand session.
- **No display** (`stagehand.agent.Headless` as the main class, with `display=none`): GLFW's own null platform with a software OpenGL context (OSMesa), and the loading screen's "click to start" answered on the game thread at its one read of the mouse.
- **The clock in Lua**: the global table `StagehandClock` (`fixed`, `frames`, `step`, `gameSeconds`, `wallSeconds`, `rate`, `setRate`).
- **A check without the game** (`stagehand.agent.Check`): fits every class of the installed game the agent would change and runs the JDK's class-file verifier on each (`crates/stagehand/tests/agent_on_game.rs` runs it where the game is installed).

It uses only the JDK (`java.lang.classfile`, `java.lang.instrument` and reflection), so it builds without the game. `classes/` holds the build stagehand embeds; CI rebuilds it from `src/` and fails when the two differ. After changing `src/`, rebuild with JDK 27:

```sh
rm -rf agent/classes && javac --release 25 -Xlint:all -Werror -d agent/classes $(find agent/src -name '*.java' | sort)
```
