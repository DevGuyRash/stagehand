use stagehand::session::Evidence;
use std::fs;

#[test]
fn only_the_run_that_claimed_the_destination_can_archive_or_write_there() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("nested/run");
    let mut winner = Evidence::new(&dir).unwrap();
    let mut loser = Evidence::new(&dir).unwrap();
    winner.claim().unwrap();
    fs::write(dir.join("report.md"), b"winner").unwrap();
    assert!(loser.claim().is_err());
    assert!(loser.archive_attempt(1).is_err());
    assert_eq!(fs::read(dir.join("report.md")).unwrap(), b"winner");
    assert!(!dir.with_file_name("run.failed-1").exists());
}

#[test]
fn each_partial_attempt_goes_to_a_new_backup_while_the_run_keeps_its_destination() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dir = root.join("world");
    fs::create_dir(root.join("world.failed-1")).unwrap();
    fs::write(root.join("world.failed-1/report.json"), b"earlier run").unwrap();
    fs::write(root.join("world.failed-2"), b"occupied file").unwrap();

    let mut evidence = Evidence::new(&dir).unwrap();
    assert!(evidence.archive_attempt(1).unwrap().is_none());
    assert!(!dir.exists());
    evidence.claim().unwrap();
    assert!(evidence.archive_attempt(1).unwrap().is_none());
    for (attempt, backup) in [(1, "world.failed-3"), (2, "world.failed-4")] {
        let bytes = format!("attempt {attempt}");
        fs::create_dir(dir.join("control")).unwrap();
        fs::write(dir.join("control/request"), &bytes).unwrap();
        fs::write(dir.join("events.jsonl"), &bytes).unwrap();
        let kept = evidence.archive_attempt(attempt).unwrap().unwrap();
        assert_eq!(kept, root.canonicalize().unwrap().join(backup));
        assert_eq!(fs::read_to_string(kept.join("control/request")).unwrap(), bytes);
        assert_eq!(fs::read_to_string(kept.join("events.jsonl")).unwrap(), bytes);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        assert!(Evidence::new(&dir).is_err(), "the original destination remains claimed across retries");
    }
    fs::write(evidence.claim().unwrap().join("report.md"), b"final").unwrap();
    assert_eq!(fs::read(dir.join("report.md")).unwrap(), b"final");
    assert_eq!(fs::read(root.join("world.failed-1/report.json")).unwrap(), b"earlier run");
    assert_eq!(fs::read(root.join("world.failed-2")).unwrap(), b"occupied file");
}
