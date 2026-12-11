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

#[cfg(unix)]
#[test]
fn jvm_evidence_paths_cannot_alias_through_lossy_unicode() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let raw_a = OsString::from_vec(b"run-\xff".to_vec());
    let raw_b = OsString::from_vec(b"run-\xfe".to_vec());
    let a = root.join(&raw_a).join("deep/evidence");
    let b = root.join(&raw_b).join("deep/evidence");
    assert_ne!(a, b);
    assert_eq!(
        format!("-cachedir={}", a.join("server-cache").display()),
        format!("-cachedir={}", b.join("server-cache").display())
    );
    assert_eq!(
        format!("-Djava.io.tmpdir={}", a.join("server-cache/tmp").display()),
        format!("-Djava.io.tmpdir={}", b.join("server-cache/tmp").display())
    );

    let existing_bad = root.join(OsString::from_vec(b"existing-\xfc".to_vec()));
    // APFS rejects the invalid name itself. No alias can reach such a directory there.
    if let Err(error) = fs::create_dir(&existing_bad) {
        assert_eq!(error.raw_os_error(), Some(libc::EILSEQ));
        for path in [a, b] {
            assert!(Evidence::new(&path).is_err());
            assert!(!path.exists());
        }
        return;
    }
    let utf8_link = root.join("utf8-link");
    symlink(&existing_bad, &utf8_link).unwrap();
    for path in [a, b, utf8_link.join("deep/evidence"), root.join("never-created/../utf8-link/deep/evidence")] {
        let err = Evidence::new(&path).err().expect("not a representable JVM evidence path");
        assert!(err.to_string().contains("valid UTF-8"), "{err:#}");
    }
    assert!(!root.join(raw_a).exists());
    assert!(!root.join(raw_b).exists());
    assert!(!root.join("never-created").exists());
    assert_eq!(fs::read_dir(existing_bad).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn jvm_evidence_accepts_valid_unicode_and_resolved_utf8_aliases() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let good = root.join("世界 � and spaces");
    fs::create_dir(&good).unwrap();
    let alias = root.join(OsString::from_vec(b"raw-alias-\xff".to_vec()));
    let alias = match symlink(&good, &alias) {
        Ok(()) => alias,
        Err(error) if error.raw_os_error() == Some(libc::EILSEQ) => {
            let alias = root.join("alias-世界");
            symlink(&good, &alias).unwrap();
            alias
        }
        Err(error) => panic!("creating the evidence alias: {error}"),
    };
    let mut evidence = Evidence::new(&alias.join("new/run")).unwrap();
    assert_eq!(evidence.claim().unwrap(), good.join("new/run"));
    assert!(good.join("new/run").is_dir());
    assert!(Evidence::new(&good.join("new/run")).is_err());
}

#[test]
fn an_evidence_sibling_with_the_same_name_prefix_is_independent() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let source = root.join("mod");
    fs::create_dir(&source).unwrap();
    let mut run = Evidence::for_mods(&root.join("mod-results/fresh"), std::slice::from_ref(&source)).unwrap();
    assert_eq!(run.claim().unwrap(), root.join("mod-results/fresh"));
    assert_eq!(fs::read_dir(source).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn claim_rechecks_an_input_alias_before_creating_evidence_parents() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let source = root.join("source");
    let new_source = root.join("new-source");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&new_source).unwrap();
    let alias = root.join("mod-alias");
    symlink(&source, &alias).unwrap();
    let dst = new_source.join("not-created/run");
    let mut run = Evidence::for_mods(&dst, std::slice::from_ref(&alias)).unwrap();
    fs::remove_file(&alias).unwrap();
    symlink(&new_source, &alias).unwrap();

    let refuse = run.claim().unwrap_err();
    assert!(refuse.is::<stagehand::session::Refused>(), "{refuse:#}");
    assert!(!new_source.join("not-created").exists());
}
