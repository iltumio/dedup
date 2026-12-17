use std::fs;
use std::process::{Command, Output};
use tempfile::{tempdir, TempDir};

struct Archive(TempDir);
impl Archive {
    fn new() -> Self {
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("src")).unwrap();
        Self(root)
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_dedup"))
            .current_dir(self.0.path())
            .args(args)
            .output()
            .unwrap()
    }
    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
    fn write(&self, name: &str, data: &str) {
        fs::write(self.0.path().join("src").join(name), data).unwrap();
    }
    fn scan(&self) {
        self.ok(&["scan", "-s", "src"]);
    }
}
#[test]
fn reads_never_initialize_a_missing_store() {
    let a = Archive::new();
    for cmd in [
        &["ls"][..],
        &["info", "/x"],
        &["cat", "/x"],
        &["duplicates"],
    ] {
        assert!(!a.run(cmd).status.success());
        assert!(!a.0.path().join(".store").exists());
    }
}

#[test]
fn replacing_a_duplicate_drops_its_old_index_entry() {
    let a = Archive::new();
    a.write("one", "old");
    a.write("two", "old");
    a.scan();
    assert!(a.ok(&["duplicates"]).contains("/two"));
    a.write("two", "new content");
    a.scan();
    assert!(!a.ok(&["duplicates"]).contains("/two"));
}
#[test]
fn prune_requires_a_directory_and_previews_type_changes() {
    let a = Archive::new();
    a.write("x", "old");
    a.scan();
    assert!(!a.run(&["scan", "-s", "src/x", "--prune"]).status.success());
    let path = a.0.path().join("src/x");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    a.write("x/y", "new");
    let preview = a.ok(&["scan", "-s", "src", "--prune", "--dry-run"]);
    assert!(preview.contains("/x"));
    assert_eq!(a.ok(&["cat", "/x"]), "old");
    a.ok(&["scan", "-s", "src", "--prune"]);
    assert!(a.ok(&["ls"]).contains("x/"));
    assert!(!a.run(&["cat", "/x"]).status.success());
    assert_eq!(a.ok(&["cat", "/x/y"]), "new");
    fs::remove_dir_all(&path).unwrap();
    a.write("x", "again");
    a.ok(&["scan", "-s", "src", "--prune"]);
    assert_eq!(a.ok(&["cat", "/x"]), "again");
    assert!(!a.run(&["cat", "/x/y"]).status.success());
}

#[test]
fn verify_scan_catches_rewrites_with_identical_timestamps() {
    let a = Archive::new();
    let p = a.0.path().join("src/a");
    let write = |data: &str, ns| {
        a.write("a", data);
        let t = std::time::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, ns);
        fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(t)
            .unwrap();
    };
    write("abc", 1);
    a.scan();
    write("xyz", 900_000_000);
    a.scan();
    assert_eq!(a.ok(&["cat", "/a"]), "xyz");
    write("123", 900_000_000);
    a.ok(&["scan", "-s", "src", "--verify"]);
    assert_eq!(a.ok(&["cat", "/a"]), "123");
}

#[cfg(unix)]
#[test]
fn literal_backslashes_and_nested_stores_are_distinct() {
    let a = Archive::new();
    fs::create_dir(a.0.path().join("src/d")).unwrap();
    a.write(r"d\x", "literal");
    a.write("d/x", "nested");
    a.ok(&["scan", "-s", "."]);
    assert_eq!(a.ok(&["cat", r"/src/d\x"]), "literal");
    assert_eq!(a.ok(&["cat", "/src/d/x"]), "nested");
    assert!(!a.ok(&["ls"]).contains(".store"));
}

#[cfg(unix)]
#[test]
fn failed_walk_never_prunes_even_in_parallel() {
    use std::os::unix::fs::PermissionsExt;
    for count in [0, 70] {
        let a = Archive::new();
        let hidden = a.0.path().join("src/hidden");
        fs::create_dir(&hidden).unwrap();
        for i in 0..count {
            a.write(&i.to_string(), "filler");
        }
        a.write("hidden/x", "original");
        a.scan();
        fs::set_permissions(&hidden, fs::Permissions::from_mode(0o000)).unwrap();
        let denied = fs::read_dir(&hidden).is_err();
        let out = a.run(&["scan", "-s", "src", "--prune"]);
        fs::set_permissions(&hidden, fs::Permissions::from_mode(0o700)).unwrap();
        if denied {
            assert!(!out.status.success());
        }
        assert_eq!(a.ok(&["cat", "/hidden/x"]), "original");
    }
}

#[test]
fn extraction_is_atomic_on_verification_error() {
    let a = Archive::new();
    a.write("file", "data");
    a.scan();
    a.ok(&["cat", "/file", "-o", "out"]);
    let mut blobs = a.0.path().join(".store/blobs");
    for _ in 0..2 {
        blobs = fs::read_dir(blobs)
            .unwrap()
            .flatten()
            .find(|f| f.path().is_dir())
            .unwrap()
            .path();
    }
    let blob = fs::read_dir(blobs)
        .unwrap()
        .flatten()
        .find(|f| f.path().extension().is_some_and(|e| e == "lz4"))
        .unwrap()
        .path();
    fs::write(blob, b"corrupt").unwrap();
    assert!(!a.run(&["cat", "/file", "-o", "out"]).status.success());
    assert_eq!(fs::read(a.0.path().join("out")).unwrap(), b"data");
    assert!(!a.run(&["verify"]).status.success());
}

#[test]
fn snapshot_restores_previous_tree_including_empty_folders() {
    let a = Archive::new();
    fs::create_dir_all(a.0.path().join("src/sub/empty")).unwrap();
    a.write("sub/file", "before");
    a.scan();
    a.ok(&["snapshot", "create", "first"]);
    assert!(!a.run(&["snapshot", "create", "first"]).status.success());
    a.write("sub/file", "after");
    a.scan();
    assert!(a.ok(&["snapshot", "list"]).contains("first"));
    a.ok(&["restore", "/sub", "-o", "out", "--snapshot", "first"]);
    assert_eq!(fs::read(a.0.path().join("out/file")).unwrap(), b"before");
    assert!(a.0.path().join("out/empty").is_dir());
    assert!(!a.run(&["restore", "/sub", "-o", "out"]).status.success());
    a.ok(&["restore", "/", "-o", "live"]);
    assert_eq!(
        fs::read(a.0.path().join("live/sub/file")).unwrap(),
        b"after"
    );
}

#[test]
fn gc_protects_history_and_checks_integrity_before_deletion() {
    let a = Archive::new();
    a.write("x", "old");
    a.scan();
    a.ok(&["snapshot", "create", "keep"]);
    a.write("x", "now");
    a.ok(&["scan", "-s", "src", "--verify"]);
    a.ok(&["verify"]);
    a.ok(&["gc", "--apply"]);
    a.ok(&["restore", "/x", "--snapshot", "keep", "-o", "old"]);
    assert_eq!(fs::read(a.0.path().join("old")).unwrap(), b"old");
    a.ok(&["snapshot", "delete", "keep"]);
    assert!(a.ok(&["gc"]).contains("Would remove 1 blob"));
    assert!(a.ok(&["gc", "--dry-run"]).contains("Would remove 1 blob"));
    assert!(a.ok(&["gc", "--apply"]).contains("Removed 1 blob"));
    assert!(a.ok(&["stats"]).contains("Reclaimable: 0 B"));
    a.ok(&["verify"]);
    assert_eq!(a.ok(&["cat", "/x"]), "now");
}

#[test]
fn legacy_migration_keeps_snapshot_only_data() {
    let a = Archive::new();
    fs::create_dir_all(a.0.path().join(".store/blobs")).unwrap();
    a.write("x", "old");
    a.scan();
    a.ok(&["snapshot", "create", "prior"]);
    a.write("x", "new version");
    a.scan();
    a.ok(&[
        "migrate",
        "--source",
        ".store",
        "--destination",
        "converted",
    ]);
    a.ok(&["gc", "--store", "converted", "--apply"]);
    a.ok(&[
        "restore",
        "/x",
        "--store",
        "converted",
        "--snapshot",
        "prior",
        "-o",
        "old",
    ]);
    assert_eq!(fs::read(a.0.path().join("old")).unwrap(), b"old");
    assert_eq!(a.ok(&["cat", "/x", "-s", "converted"]), "new version");
}

#[test]
fn damaged_index_blocks_gc_and_can_be_rebuilt() {
    let a = Archive::new();
    a.write("one", "same");
    a.write("two", "same");
    a.scan();
    let root = a.0.path().join(".store");
    {
        let store = dedup_core::Store::open_existing(&root).unwrap();
        let meta = store.get_file("/one").unwrap().unwrap();
        // Simulate an index written by an older client.
        store
            .metadata
            .insert_file("/one", &meta, "obsolete-key")
            .unwrap();
    }
    assert!(!a.run(&["verify"]).status.success());
    assert!(!a.run(&["gc", "--apply"]).status.success());
    a.ok(&["verify", "--repair-index"]);
    a.ok(&["verify"]);
    assert!(a.ok(&["duplicates"]).contains("/one"));
}

#[test]
fn dry_runs_leave_temporary_files_alone() {
    let a = Archive::new();
    a.write("item", "same");
    a.scan();
    let key = dedup_core::cid::compute_cid(b"same");
    let temp = a.0.path().join(format!(".store/blobs/{key}.42.0.tmp"));
    fs::write(&temp, b"temp").unwrap();
    a.ok(&["scan", "-s", "src", "--prune", "--dry-run"]);
    a.ok(&["gc", "--dry-run"]);
    assert!(temp.is_file());
}

#[test]
fn gc_never_sweeps_on_damaged_live_content() {
    let a = Archive::new();
    a.write("f", "keep");
    a.scan();
    let path = a.0.path().join(".store");
    let store = dedup_core::Store::open_existing(&path).unwrap();
    let stale = b"unreferenced";
    let cid = dedup_core::cid::compute_cid(stale);
    store.content.store(&cid, stale).unwrap();
    drop(store);
    let blob = |bytes: &[u8]| {
        let cid = dedup_core::cid::compute_cid(bytes);
        let digest = cid.hash().digest();
        path.join(format!(
            "blobs/{:02x}/{:x}/{cid}.lz4",
            digest[0],
            digest[1] >> 4
        ))
    };
    fs::write(blob(b"keep"), b"broken").unwrap();
    assert!(!a.run(&["gc", "--apply"]).status.success());
    assert!(blob(stale).is_file());
    assert!(!a.run(&["restore", "-o", "out"]).status.success());
    assert!(!a.0.path().join("out").exists());
    a.ok(&["scan", "-s", "src", "--verify"]);
    a.ok(&["gc", "--apply"]);
    assert!(!blob(stale).exists());
}

#[cfg(unix)]
#[test]
fn restore_keeps_precise_times_and_unprivileged_modes() {
    use std::os::unix::fs::PermissionsExt;
    let a = Archive::new();
    let src = a.0.path().join("src");
    fs::create_dir(src.join("d")).unwrap();
    a.write("d/file", "payload");
    for (name, mode) in [("d/file", 0o640), ("d", 0o750)] {
        let path = src.join(name);
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        fs::File::open(&path)
            .unwrap()
            .set_modified(
                std::time::UNIX_EPOCH + std::time::Duration::new(1_600_000_000, 123_456_789),
            )
            .unwrap();
    }
    a.scan();
    a.ok(&["restore", "-o", "dest"]);
    for name in ["d", "d/file"] {
        let original = fs::metadata(src.join(name)).unwrap();
        let restored = fs::metadata(a.0.path().join("dest").join(name)).unwrap();
        assert_eq!(original.modified().unwrap(), restored.modified().unwrap());
        assert_eq!(original.permissions().mode(), restored.permissions().mode());
    }
}

#[test]
fn ignored_subtrees_are_preserved_by_prune() {
    let a = Archive::new();
    fs::create_dir(a.0.path().join("src/target")).unwrap();
    a.write("target/keep", "original");
    a.write("gone", "delete");
    a.scan();
    fs::remove_file(a.0.path().join("src/gone")).unwrap();
    a.ok(&["scan", "-s", "src", "--ignore-rust-target", "--prune"]);
    assert_eq!(a.ok(&["cat", "/target/keep"]), "original");
    assert!(!a.run(&["cat", "/gone"]).status.success());
}

#[test]
fn gc_preview_names_only_unreferenced_blobs_and_preserves_shared_chunks() {
    let a = Archive::new();
    let mut different = vec![0; 1024 * 1024];
    different[0] = 1;
    let src = a.0.path().join("src");
    fs::write(src.join("one"), &different).unwrap();
    fs::write(src.join("two"), vec![0; 1024 * 1024]).unwrap();
    a.scan();
    assert!(!a.ok(&["stats"]).contains("Shared: 0 B"));
    fs::remove_file(src.join("one")).unwrap();
    a.ok(&["scan", "-s", "src", "--prune"]);
    let plan = a.ok(&["gc", "--dry-run"]);
    assert!(plan.contains(".lz4"));
    assert!(plan.contains(&dedup_core::cid::compute_cid(&different).to_string()));
    a.ok(&["gc", "--apply"]);
    a.ok(&["verify"]);
    assert_eq!(a.run(&["cat", "/two"]).stdout, vec![0; 1024 * 1024]);
}
