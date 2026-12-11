use super::{Lab, text};

#[test]
fn clock_pilot_is_only_allowed_in_the_requested_stock_no_display_solo_context() {
    let lab = Lab::quick(32.0);
    let forbidden: &[&[&str]] = &[
        &[],
        &["--single-player", "--no-display"],
        &["--single-player", "--tick", "1"],
        &["--single-player", "--no-display", "--tick", "max"],
        &["--single-player", "--no-display", "--tick", "2"],
        &["--single-player", "--no-display", "--tick", "1", "--mod", "other"],
        &["--single-player", "--no-display", "--tick", "1", "--debug"],
        &["--single-player", "--no-display", "--tick", "1", "--clients", "0"],
    ];
    for extra in forbidden {
        let mut args = vec!["session", "--clock-pilot", "--game", "missing", "--evidence", "ev", "--no-wait"];
        args.extend_from_slice(extra);
        let out = lab.run(&args);
        let error = text(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {error}");
        assert!(error.contains("--clock-pilot needs --single-player --no-display --tick 1"), "{args:?}: {error}");
        assert!(!lab.path("ev").exists());
    }
    let out = lab.run(&[
        "session",
        "--clock-pilot",
        "--single-player",
        "--no-display",
        "--tick",
        "1",
        "--game",
        "missing",
        "--evidence",
        "ev",
        "--no-wait",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("no Project Zomboid"));
    assert!(!lab.path("ev").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn clock_pilot_refuses_an_unverified_engine_class_before_game_or_evidence() {
    use std::fs::File;
    use std::io::Write;

    let lab = Lab::quick(32.0);
    let game = super::fake_game(&lab.path("game"));
    let mut jar = zip::ZipWriter::new(File::create(game.join("projectzomboid.jar")).unwrap());
    jar.start_file("zombie/GameTime.class", zip::write::SimpleFileOptions::default()).unwrap();
    jar.write_all(b"deliberately not the inspected engine class").unwrap();
    jar.finish().unwrap();
    let out = lab
        .cmd()
        .args(["session", "--clock-pilot", "--single-player", "--no-display", "--tick", "1", "--game"])
        .arg(&game)
        .args(["--evidence", "ev", "--no-wait"])
        .output()
        .unwrap();
    let error = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{error}");
    assert!(error.contains("clock pilot: unverified GameTime class"), "{error}");
    assert!(!lab.path("ev").exists());
}
