//! The lab's agent against the installed game's own classes, without starting the game: every class a fixed-clock lab
//! game would change is fitted and checked by the JDK's class-file verifier (`stagehand.agent.Check`). Skipped where
//! no game is installed (CI).

#[test]
fn the_agent_fits_and_verifies_the_installed_games_classes() {
    let Ok(game) = stagehand::game::find(None) else {
        eprintln!("no game installed: skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let jar = dir.path().join("stagehand-agent.jar");
    stagehand::session::agent::write_jar(&jar).unwrap();
    // A light JVM (no game, half a GiB) under the machine's guard: its CPUs and priority, the game's own scrubbed
    // environment, and the memory watch, ended if it outlasts five minutes.
    let (config, _) = stagehand::machine::Config::load().unwrap();
    let limits = stagehand::machine::Limits::from_config(&config).unwrap();
    let separator = if cfg!(windows) { ";" } else { ":" };
    let mut java = stagehand::game::java(&game, &limits);
    java.args(["-Xmx512m", "-cp"])
        .arg(format!("{}{separator}{}", jar.display(), game.jar.display()))
        .arg(stagehand::session::agent::CHECK_MAIN)
        .arg(&game.jar);
    let (mut command, enforcement) = stagehand::machine::guard::prepare(&java, &limits);
    command.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::inherit());
    let mut run = stagehand::machine::Guarded::spawn(command, enforcement, &limits).unwrap();
    let mut pipe = run.take_stdout().unwrap();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut pipe, &mut text).unwrap();
        text
    });
    let outcome = run.watch(Some(std::time::Duration::from_secs(300))).unwrap();
    let stdout = reader.join().unwrap();
    let code = match outcome {
        stagehand::machine::Outcome::Exited(status) => status.code(),
        stagehand::machine::Outcome::Stopped { stop, .. } => panic!("the guard stopped the check: {stop:?}"),
    };
    assert_eq!(code, Some(0), "{stdout}");
    // What the fixed tick needs (the frame timing, the frame rate, the clock in Lua), and the gameplay timers the
    // reviews found reading the wall clock: a lunge's timing, the walk-toward retry, aggro, bumping, the engine's
    // throttles.
    for class in [
        "zombie/FPSTracking",
        "zombie/GameWindow",
        "zombie/core/PerformanceSettings",
        "zombie/Lua/LuaManager",
        "zombie/Lua/LuaManager$GlobalObject",
        "zombie/gameStates/GameLoadingState",
        "zombie/ai/states/LungeState",
        "zombie/ai/states/WalkTowardState",
        "zombie/characters/IsoZombie$Aggro",
        "zombie/iso/IsoMovingObject",
        "zombie/core/utils/UpdateLimit",
        // With no display, the pixel writes software OpenGL spent the render thread's time on: clears, then the
        // sprites' and models' draws.
        "zombie/IndieGL",
        "zombie/core/textures/TextureFBO",
        "zombie/core/SpriteRenderer$RingBuffer",
        "zombie/core/skinnedmodel/model/VertexBufferObject",
        // The worker threads in step with the tick: paths, lighting, chunk streaming, regions.
        "zombie/pathfind/Sync",
        "zombie/pathfind/PolygonalMap2$PMThread",
        "zombie/pathfind/nativeCode/PathfindNativeThread",
        "zombie/iso/LightingThread",
        "zombie/iso/WorldStreamer",
        "zombie/iso/areas/isoregion/IsoRegionWorker",
        "zombie/MainThread",
    ] {
        assert!(stdout.lines().any(|l| l == format!("fitted {class}")), "{class} was not fitted:\n{stdout}");
    }
    assert!(stdout.contains(" failed") && stdout.contains(", 0 failed"), "{stdout}");
}
