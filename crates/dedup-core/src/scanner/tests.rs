use super::archive::{build_directory_archive, is_scan_cancelled_error};
use super::ingestion::unchanged_file_metadata;
use super::*;
use crate::types::{BuiltinScanPreset, ScanRule, ScanRuleAction};
use tempfile::TempDir;

fn setup_test_store() -> (TempDir, TempDir, ContentStore, MetadataDb) {
    let source_dir = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();

    let content_store = ContentStore::open(store_dir.path()).unwrap();
    let db_path = store_dir.path().join("metadata.redb");
    let metadata_db = MetadataDb::open(&db_path).unwrap();

    (source_dir, store_dir, content_store, metadata_db)
}

#[test]
fn ignore_rule_skips_matching_directory_and_children() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::create_dir_all(source_dir.path().join("target/debug")).unwrap();
    fs::write(source_dir.path().join("target/debug/app"), b"binary").unwrap();
    fs::write(source_dir.path().join("src.rs"), b"source").unwrap();

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            rules: vec![ScanRule::new(r"(^|/)target$", ScanRuleAction::Ignore)],
            ..ScanOptions::default()
        },
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.total_files, 1);
    assert_eq!(stats.skipped_files, 1);
    assert!(metadata_db.get_file("/repo/src.rs").unwrap().is_some());
    assert!(metadata_db
        .get_file("/repo/target/debug/app")
        .unwrap()
        .is_none());
    assert!(metadata_db.list_dir("/repo/target").unwrap().is_empty());
}

#[test]
fn builtin_ignore_presets_skip_common_project_artifacts() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::create_dir_all(source_dir.path().join("target/debug")).unwrap();
    fs::write(source_dir.path().join("target/debug/app"), b"rust").unwrap();
    fs::create_dir_all(source_dir.path().join("app/node_modules/react")).unwrap();
    fs::write(
        source_dir.path().join("app/node_modules/react/index.js"),
        b"node",
    )
    .unwrap();
    fs::create_dir_all(source_dir.path().join("service/.venv/bin")).unwrap();
    fs::write(
        source_dir.path().join("service/.venv/bin/python"),
        b"python",
    )
    .unwrap();
    fs::create_dir_all(source_dir.path().join("other/venv/bin")).unwrap();
    fs::write(source_dir.path().join("other/venv/bin/python"), b"python").unwrap();
    fs::write(source_dir.path().join("keep.txt"), b"keep").unwrap();

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            rules: vec![
                ScanRule::builtin(BuiltinScanPreset::RustTarget),
                ScanRule::builtin(BuiltinScanPreset::NodeModules),
                ScanRule::builtin(BuiltinScanPreset::PythonVenv),
            ],
            ..ScanOptions::default()
        },
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.total_files, 1);
    assert_eq!(stats.skipped_files, 4);
    assert!(metadata_db.get_file("/repo/keep.txt").unwrap().is_some());
    assert!(metadata_db
        .get_file("/repo/target/debug/app")
        .unwrap()
        .is_none());
    assert!(metadata_db
        .get_file("/repo/app/node_modules/react/index.js")
        .unwrap()
        .is_none());
    assert!(metadata_db
        .get_file("/repo/service/.venv/bin/python")
        .unwrap()
        .is_none());
    assert!(metadata_db
        .get_file("/repo/other/venv/bin/python")
        .unwrap()
        .is_none());
}

#[test]
fn archive_rule_stores_matching_directory_as_tar() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::create_dir_all(source_dir.path().join("cache/sub")).unwrap();
    fs::write(source_dir.path().join("cache/sub/item"), b"cached").unwrap();
    fs::write(source_dir.path().join("keep.txt"), b"keep").unwrap();

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            rules: vec![ScanRule::new(r"(^|/)cache$", ScanRuleAction::Archive)],
            ..ScanOptions::default()
        },
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.total_files, 2);
    assert!(metadata_db.get_file("/repo/cache.tar").unwrap().is_some());
    assert!(metadata_db
        .get_file("/repo/cache/sub/item")
        .unwrap()
        .is_none());
    assert!(metadata_db.get_file("/repo/keep.txt").unwrap().is_some());

    let archive_meta = metadata_db.get_file("/repo/cache.tar").unwrap().unwrap();
    let archive_cid = cid_util::cid_from_bytes(&archive_meta.cid).unwrap();
    let archive_bytes = content_store.read(&archive_cid).unwrap();
    let mut archive = tar::Archive::new(std::io::Cursor::new(archive_bytes));
    let names: Vec<String> = archive
        .entries()
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();

    assert!(names.contains(&"cache/sub/item".to_string()));
}

#[test]
fn archive_rule_skips_real_file_colliding_with_archive_path() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::create_dir(source_dir.path().join("cache")).unwrap();
    fs::write(source_dir.path().join("cache/item"), b"cached").unwrap();
    fs::write(source_dir.path().join("cache.tar"), b"real cache tar").unwrap();

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            rules: vec![ScanRule::new(r"(^|/)cache$", ScanRuleAction::Archive)],
            ..ScanOptions::default()
        },
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.total_files, 1);
    assert_eq!(stats.skipped_files, 1);

    let meta = metadata_db
        .get_file("/repo/cache.tar")
        .unwrap()
        .expect("archive metadata should exist");
    let cid = cid_util::cid_from_bytes(&meta.cid).unwrap();
    let bytes = content_store.read(&cid).unwrap();
    assert_ne!(bytes, b"real cache tar");
}

#[test]
fn archive_rule_preserves_empty_directory_root_entry() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::create_dir(source_dir.path().join("cache")).unwrap();

    scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            rules: vec![ScanRule::new(r"(^|/)cache$", ScanRuleAction::Archive)],
            ..ScanOptions::default()
        },
        |_| {},
    )
    .unwrap();

    let archive_meta = metadata_db
        .get_file("/repo/cache.tar")
        .unwrap()
        .expect("expected cache.tar metadata");
    let archive_cid = cid_util::cid_from_bytes(&archive_meta.cid).unwrap();
    let archive_bytes = content_store.read(&archive_cid).unwrap();
    let mut archive = tar::Archive::new(std::io::Cursor::new(archive_bytes));
    let entries: Vec<(String, tar::EntryType)> = archive
        .entries()
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let path = entry.path().unwrap().to_string_lossy().to_string();
            let entry_type = entry.header().entry_type();
            (path, entry_type)
        })
        .collect();

    assert!(entries.iter().any(|(path, entry_type)| {
        (path == "cache" || path == "cache/") && *entry_type == tar::EntryType::Directory
    }));
}

#[cfg(unix)]
#[test]
fn archive_rule_preserves_backslashes_inside_path_components() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::create_dir(source_dir.path().join("cache")).unwrap();
    fs::write(source_dir.path().join("cache").join(r"a\b"), b"cached").unwrap();

    scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            rules: vec![ScanRule::new(r"(^|/)cache$", ScanRuleAction::Archive)],
            ..ScanOptions::default()
        },
        |_| {},
    )
    .unwrap();

    let archive_meta = metadata_db
        .get_file("/repo/cache.tar")
        .unwrap()
        .expect("expected cache.tar metadata");
    let archive_cid = cid_util::cid_from_bytes(&archive_meta.cid).unwrap();
    let archive_bytes = content_store.read(&archive_cid).unwrap();
    let mut archive = tar::Archive::new(std::io::Cursor::new(archive_bytes));
    let names: Vec<String> = archive
        .entries()
        .unwrap()
        .map(|entry| entry.unwrap().path().unwrap().to_string_lossy().to_string())
        .collect();

    assert!(names.contains(&r"cache/a\b".to_string()));
    assert!(!names.contains(&"cache/a/b".to_string()));
}

#[test]
fn scan_rules_do_not_match_scan_root() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::write(source_dir.path().join("file.txt"), b"content").unwrap();

    scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            rules: vec![ScanRule::new(r"^$", ScanRuleAction::Archive)],
            ..ScanOptions::default()
        },
        |_| {},
    )
    .unwrap();

    assert!(metadata_db.get_file("/repo.tar").unwrap().is_none());
    assert!(metadata_db.get_file("/repo/file.txt").unwrap().is_some());
}

#[test]
fn archive_collision_does_not_treat_root_tar_as_archived_root() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::write(source_dir.path().join(".tar"), b"root tar").unwrap();

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            rules: vec![ScanRule::new(r"^$", ScanRuleAction::Archive)],
            ..ScanOptions::default()
        },
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.total_files, 1);
    assert_eq!(stats.skipped_files, 0);

    let meta = metadata_db
        .get_file("/repo/.tar")
        .unwrap()
        .expect("root .tar file should be stored");
    let cid = cid_util::cid_from_bytes(&meta.cid).unwrap();
    let bytes = content_store.read(&cid).unwrap();
    assert_eq!(bytes, b"root tar");
}

#[test]
fn archive_collision_does_not_match_trailing_slash_synthetic_path() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::create_dir(source_dir.path().join("foo")).unwrap();
    fs::write(source_dir.path().join("foo/.tar"), b"nested tar").unwrap();

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            rules: vec![ScanRule::new(r"^foo/$", ScanRuleAction::Archive)],
            ..ScanOptions::default()
        },
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.total_files, 1);
    assert_eq!(stats.skipped_files, 0);

    let meta = metadata_db
        .get_file("/repo/foo/.tar")
        .unwrap()
        .expect("nested .tar file should be stored");
    let cid = cid_util::cid_from_bytes(&meta.cid).unwrap();
    let bytes = content_store.read(&cid).unwrap();
    assert_eq!(bytes, b"nested tar");
}

#[test]
fn archive_rule_matching_regular_file_skips_it() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::write(source_dir.path().join("cache"), b"not a directory").unwrap();

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            rules: vec![ScanRule::new(r"(^|/)cache$", ScanRuleAction::Archive)],
            ..ScanOptions::default()
        },
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.total_files, 0);
    assert_eq!(stats.skipped_files, 1);
    assert!(metadata_db.get_file("/repo/cache").unwrap().is_none());
    assert!(metadata_db.get_file("/repo/cache.tar").unwrap().is_none());
}

#[test]
fn scan_rules_use_first_match() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::create_dir_all(source_dir.path().join("cache/sub")).unwrap();
    fs::write(source_dir.path().join("cache/sub/item"), b"cached").unwrap();
    fs::write(source_dir.path().join("cache.tar"), b"real cache tar").unwrap();

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            rules: vec![
                ScanRule::new(r"(^|/)cache$", ScanRuleAction::Ignore),
                ScanRule::new(r"(^|/)cache$", ScanRuleAction::Archive),
            ],
            ..ScanOptions::default()
        },
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.total_files, 1);
    assert_eq!(stats.skipped_files, 1);
    assert!(metadata_db
        .get_file("/repo/cache/sub/item")
        .unwrap()
        .is_none());

    let meta = metadata_db
        .get_file("/repo/cache.tar")
        .unwrap()
        .expect("real cache.tar file should be stored");
    let cid = cid_util::cid_from_bytes(&meta.cid).unwrap();
    let bytes = content_store.read(&cid).unwrap();
    assert_eq!(bytes, b"real cache tar");
}

#[test]
fn invalid_scan_rule_regex_fails_before_storing_metadata() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();
    fs::write(source_dir.path().join("file.txt"), b"content").unwrap();

    let err = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            rules: vec![ScanRule::new("[", ScanRuleAction::Ignore)],
            ..ScanOptions::default()
        },
        |_| {},
    )
    .unwrap_err();

    assert!(err.to_string().contains("invalid scan rule regex"));
    assert!(metadata_db.get_file("/repo/file.txt").unwrap().is_none());
}

#[test]
fn default_scan_still_indexes_git_directory_entries() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::create_dir(source_dir.path().join(".git")).unwrap();
    fs::write(
        source_dir.path().join(".git/HEAD"),
        b"ref: refs/heads/main\n",
    )
    .unwrap();
    fs::create_dir_all(source_dir.path().join(".git/refs/heads")).unwrap();
    fs::write(source_dir.path().join(".git/refs/heads/main"), b"abc123\n").unwrap();

    let stats = scan_directory_into(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.total_files, 2);
    assert!(metadata_db.get_file("/repo/.git/HEAD").unwrap().is_some());
    assert!(metadata_db
        .get_file("/repo/.git/refs/heads/main")
        .unwrap()
        .is_some());
    assert!(metadata_db.get_file("/repo/.git.tar").unwrap().is_none());
}

#[test]
fn scan_options_default_does_not_bundle_git_directories() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::create_dir(source_dir.path().join(".git")).unwrap();
    fs::write(
        source_dir.path().join(".git/HEAD"),
        b"ref: refs/heads/main\n",
    )
    .unwrap();

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions::default(),
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.total_files, 1);
    assert!(metadata_db.get_file("/repo/.git/HEAD").unwrap().is_some());
    assert!(metadata_db.get_file("/repo/.git.tar").unwrap().is_none());
}

#[test]
fn bundle_git_dirs_stores_single_git_tar_file() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::create_dir(source_dir.path().join(".git")).unwrap();
    fs::write(
        source_dir.path().join(".git/HEAD"),
        b"ref: refs/heads/main\n",
    )
    .unwrap();
    fs::create_dir_all(source_dir.path().join(".git/refs/heads")).unwrap();
    fs::write(source_dir.path().join(".git/refs/heads/main"), b"abc123\n").unwrap();
    fs::write(source_dir.path().join("tracked.txt"), b"tracked\n").unwrap();

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            bundle_git_dirs: true,
            rules: Vec::new(),
            prune_deleted: false,
            parallelism: None,
            ..Default::default()
        },
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.total_files, 2);
    assert!(metadata_db.get_file("/repo/tracked.txt").unwrap().is_some());

    let git_tar_meta = metadata_db
        .get_file("/repo/.git.tar")
        .unwrap()
        .expect("expected .git.tar metadata");
    assert!(metadata_db.get_file("/repo/.git/HEAD").unwrap().is_none());
    assert!(metadata_db
        .get_file("/repo/.git/refs/heads/main")
        .unwrap()
        .is_none());

    let git_tar_cid = cid_util::cid_from_bytes(&git_tar_meta.cid).unwrap();
    let git_tar_data = content_store.read(&git_tar_cid).unwrap();
    let mut archive = tar::Archive::new(std::io::Cursor::new(git_tar_data));
    let mut archive_paths: Vec<String> = archive
        .entries()
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    archive_paths.sort();

    assert!(archive_paths.contains(&".git/HEAD".to_string()));
    assert!(archive_paths.contains(&".git/refs/heads/main".to_string()));
}

#[test]
fn bundled_identical_git_dirs_are_counted_as_duplicates() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    for repo in ["one", "two"] {
        let git_dir = source_dir.path().join(repo).join(".git");
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(git_dir.join("refs/heads/main"), b"abc123\n").unwrap();
    }

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            bundle_git_dirs: true,
            rules: Vec::new(),
            prune_deleted: false,
            parallelism: None,
            ..Default::default()
        },
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.total_files, 2);
    assert_eq!(stats.unique_blobs, 1);
    assert_eq!(stats.duplicate_files, 1);

    let one_git_tar_meta = metadata_db
        .get_file("/repo/one/.git.tar")
        .unwrap()
        .expect("expected one/.git.tar metadata");
    let two_git_tar_meta = metadata_db
        .get_file("/repo/two/.git.tar")
        .unwrap()
        .expect("expected two/.git.tar metadata");
    assert_eq!(one_git_tar_meta.cid, two_git_tar_meta.cid);
    assert!(metadata_db
        .get_file("/repo/one/.git/HEAD")
        .unwrap()
        .is_none());
    assert!(metadata_db
        .get_file("/repo/two/.git/HEAD")
        .unwrap()
        .is_none());
}

#[test]
fn bundle_git_dirs_skips_real_file_colliding_with_git_tar_path() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::create_dir(source_dir.path().join(".git")).unwrap();
    fs::write(
        source_dir.path().join(".git/HEAD"),
        b"ref: refs/heads/main\n",
    )
    .unwrap();
    fs::write(source_dir.path().join(".git.tar"), b"real file bytes").unwrap();

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            bundle_git_dirs: true,
            rules: Vec::new(),
            prune_deleted: false,
            parallelism: None,
            ..Default::default()
        },
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.skipped_files, 1);

    let git_tar_meta = metadata_db
        .get_file("/repo/.git.tar")
        .unwrap()
        .expect("expected .git.tar metadata");
    let git_tar_cid = cid_util::cid_from_bytes(&git_tar_meta.cid).unwrap();
    let git_tar_data = content_store.read(&git_tar_cid).unwrap();

    assert_ne!(git_tar_data, b"real file bytes");

    let mut archive = tar::Archive::new(std::io::Cursor::new(git_tar_data));
    let archive_paths: Vec<String> = archive
        .entries()
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();

    assert!(archive_paths.contains(&".git/HEAD".to_string()));
}

#[cfg(unix)]
#[test]
fn bundle_git_dirs_does_not_bundle_symlink_named_git() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    let outside_dir = TempDir::new().unwrap();
    fs::write(outside_dir.path().join("HEAD"), b"outside git data").unwrap();
    std::os::unix::fs::symlink(outside_dir.path(), source_dir.path().join(".git")).unwrap();

    let _stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            bundle_git_dirs: true,
            rules: Vec::new(),
            prune_deleted: false,
            parallelism: None,
            ..Default::default()
        },
        |_| {},
    )
    .unwrap();

    assert!(metadata_db.get_file("/repo/.git.tar").unwrap().is_none());
}

#[test]
fn bundle_git_dirs_skips_real_directory_colliding_with_git_tar_path() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::create_dir(source_dir.path().join(".git")).unwrap();
    fs::write(
        source_dir.path().join(".git/HEAD"),
        b"ref: refs/heads/main\n",
    )
    .unwrap();
    fs::create_dir(source_dir.path().join(".git.tar")).unwrap();
    fs::write(source_dir.path().join(".git.tar/nested"), b"nested").unwrap();

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            bundle_git_dirs: true,
            rules: Vec::new(),
            prune_deleted: false,
            parallelism: None,
            ..Default::default()
        },
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.skipped_files, 1);
    assert!(metadata_db.get_file("/repo/.git.tar").unwrap().is_some());
    let repo_entries = metadata_db.list_dir("/repo").unwrap();
    let git_tar_entry = repo_entries
        .iter()
        .find(|entry| entry.name == ".git.tar")
        .expect("expected .git.tar entry");
    assert!(!git_tar_entry.is_dir);
    assert!(metadata_db
        .get_file("/repo/.git.tar/nested")
        .unwrap()
        .is_none());
}

#[test]
fn build_git_archive_observes_cancellation_while_streaming_file() {
    let source_dir = TempDir::new().unwrap();
    let git_dir = source_dir.path().join(".git");

    fs::create_dir(&git_dir).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();

    use std::sync::atomic::{AtomicUsize, Ordering};
    let cancel_checks = AtomicUsize::new(0);
    let result = build_directory_archive(".git", &git_dir, &|| {
        cancel_checks.fetch_add(1, Ordering::SeqCst) >= 3
    });

    let err = result.unwrap_err();
    assert!(is_scan_cancelled_error(&err));
}

#[test]
fn bundled_git_scan_honors_cancellation() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    let git_dir = source_dir.path().join(".git");
    let objects_dir = git_dir.join("objects/aa");
    fs::create_dir_all(&objects_dir).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    for index in 0..16 {
        fs::write(
            objects_dir.join(format!("{index:02x}")),
            format!("object {index}\n"),
        )
        .unwrap();
    }

    use std::sync::atomic::{AtomicUsize, Ordering};
    const CANCEL_AFTER_CHECKS: usize = 6;
    let cancel_checks = AtomicUsize::new(0);
    let result = scan_directory_into_with_options_and_cancellation(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions {
            bundle_git_dirs: true,
            rules: Vec::new(),
            prune_deleted: false,
            parallelism: None,
            ..Default::default()
        },
        |_| {},
        || cancel_checks.fetch_add(1, Ordering::SeqCst) >= CANCEL_AFTER_CHECKS,
    );

    let err = result.unwrap_err();
    assert!(is_scan_cancelled_error(&err));
    assert!(cancel_checks.load(Ordering::SeqCst) > CANCEL_AFTER_CHECKS);
    assert!(metadata_db.get_file("/repo/.git.tar").unwrap().is_none());
    assert!(!store_dir.path().join("errors_repo.log").exists());
}

#[test]
fn scan_simple_directory() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::write(source_dir.path().join("hello.txt"), b"hello world").unwrap();
    fs::write(source_dir.path().join("bye.txt"), b"goodbye world").unwrap();
    fs::create_dir(source_dir.path().join("subdir")).unwrap();
    fs::write(
        source_dir.path().join("subdir/nested.txt"),
        b"nested content",
    )
    .unwrap();

    let stats = scan_directory(
        source_dir.path(),
        store_dir.path(),
        &content_store,
        &metadata_db,
    )
    .unwrap();

    assert_eq!(stats.total_files, 3);
    assert_eq!(stats.total_dirs, 1);
    assert_eq!(stats.unique_blobs, 3);
    assert_eq!(stats.duplicate_files, 0);
    assert_eq!(stats.skipped_files, 0);
}

#[test]
fn scan_detects_duplicates() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::write(source_dir.path().join("file1.txt"), b"identical").unwrap();
    fs::write(source_dir.path().join("file2.txt"), b"identical").unwrap();
    fs::write(source_dir.path().join("unique.txt"), b"different").unwrap();

    let stats = scan_directory(
        source_dir.path(),
        store_dir.path(),
        &content_store,
        &metadata_db,
    )
    .unwrap();

    assert_eq!(stats.total_files, 3);
    assert_eq!(stats.unique_blobs, 2);
    assert_eq!(stats.duplicate_files, 1);
}

#[test]
fn scan_metadata_queryable() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::write(source_dir.path().join("test.txt"), b"test content").unwrap();

    scan_directory(
        source_dir.path(),
        store_dir.path(),
        &content_store,
        &metadata_db,
    )
    .unwrap();

    let meta = metadata_db.get_file("/test.txt").unwrap();
    assert!(meta.is_some());
    let meta = meta.unwrap();
    assert_eq!(meta.original_size, 12);
}

#[test]
fn scan_into_subdirectory() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::write(source_dir.path().join("a.txt"), b"aaa").unwrap();
    fs::write(source_dir.path().join("b.txt"), b"bbb").unwrap();

    let stats = scan_directory_into(
        source_dir.path(),
        "/photos/vacation",
        store_dir.path(),
        &content_store,
        &metadata_db,
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.total_files, 2);

    // Files should be under the target prefix
    assert!(metadata_db
        .get_file("/photos/vacation/a.txt")
        .unwrap()
        .is_some());
    assert!(metadata_db
        .get_file("/photos/vacation/b.txt")
        .unwrap()
        .is_some());
    // Root-level should not have them
    assert!(metadata_db.get_file("/a.txt").unwrap().is_none());

    // Parent dirs should be created
    let root_entries = metadata_db.list_dir("/").unwrap();
    let names: Vec<&str> = root_entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"photos"));
}

#[test]
fn incremental_scan_preserves_existing() {
    let (source1, store_dir, content_store, metadata_db) = setup_test_store();

    // First scan
    fs::write(source1.path().join("original.txt"), b"original").unwrap();
    scan_directory(
        source1.path(),
        store_dir.path(),
        &content_store,
        &metadata_db,
    )
    .unwrap();

    // Second scan into a subdirectory
    let source2 = TempDir::new().unwrap();
    fs::write(source2.path().join("new.txt"), b"new content").unwrap();
    scan_directory_into(
        source2.path(),
        "/imported",
        store_dir.path(),
        &content_store,
        &metadata_db,
        |_| {},
    )
    .unwrap();

    // Both should be queryable
    assert!(metadata_db.get_file("/original.txt").unwrap().is_some());
    assert!(metadata_db.get_file("/imported/new.txt").unwrap().is_some());
}

#[test]
fn progress_callback_fires() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::write(source_dir.path().join("a.txt"), b"aaa").unwrap();
    fs::write(source_dir.path().join("b.txt"), b"bbb").unwrap();

    use std::sync::atomic::{AtomicU64, Ordering};
    let count = AtomicU64::new(0);
    scan_directory_into(
        source_dir.path(),
        "/",
        store_dir.path(),
        &content_store,
        &metadata_db,
        |_p| {
            count.fetch_add(1, Ordering::Relaxed);
        },
    )
    .unwrap();

    assert!(count.load(Ordering::Relaxed) >= 2);
}

#[test]
fn cancellable_scan_stops_after_cancellation_request() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::write(source_dir.path().join("a.txt"), b"aaa").unwrap();
    fs::write(source_dir.path().join("b.txt"), b"bbb").unwrap();

    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let cancelled = AtomicBool::new(false);
    let progress_count = AtomicU64::new(0);

    let result = scan_directory_into_with_cancellation(
        source_dir.path(),
        "/",
        store_dir.path(),
        &content_store,
        &metadata_db,
        |_p| {
            progress_count.fetch_add(1, Ordering::Relaxed);
            cancelled.store(true, Ordering::Relaxed);
        },
        || cancelled.load(Ordering::Relaxed),
    );

    assert!(result.unwrap_err().to_string().contains("scan cancelled"));
    assert_eq!(progress_count.load(Ordering::Relaxed), 1);

    let entries = metadata_db.list_dir("/").unwrap();
    let files: Vec<_> = entries.iter().filter(|entry| !entry.is_dir).collect();
    assert_eq!(files.len(), 0);
}

#[test]
fn builtin_scan_presets_expand_to_rules() {
    let git = ScanRule::builtin(BuiltinScanPreset::Git);
    assert_eq!(git.pattern, r"(^|/)\.git$");
    assert_eq!(git.action, ScanRuleAction::Archive);

    let rust = ScanRule::builtin(BuiltinScanPreset::RustTarget);
    assert_eq!(rust.pattern, r"(^|/)target$");
    assert_eq!(rust.action, ScanRuleAction::Ignore);

    let node = ScanRule::builtin(BuiltinScanPreset::NodeModules);
    assert_eq!(node.pattern, r"(^|/)node_modules$");
    assert_eq!(node.action, ScanRuleAction::Ignore);

    let python = ScanRule::builtin(BuiltinScanPreset::PythonVenv);
    assert_eq!(python.pattern, r"(^|/)(\.venv|venv)$");
    assert_eq!(python.action, ScanRuleAction::Ignore);
}

#[test]
fn scan_options_default_has_no_rules() {
    let options = ScanOptions::default();
    assert!(!options.bundle_git_dirs);
    assert!(options.rules.is_empty());
}

#[test]
fn rescan_skips_unchanged_files() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::write(source_dir.path().join("a.txt"), b"alpha").unwrap();
    fs::write(source_dir.path().join("b.txt"), b"beta").unwrap();

    let first = scan_directory(
        source_dir.path(),
        store_dir.path(),
        &content_store,
        &metadata_db,
    )
    .unwrap();
    assert_eq!(first.total_files, 2);
    assert_eq!(first.unchanged_files, 0);
    assert_eq!(first.unique_blobs, 2);

    let second = scan_directory(
        source_dir.path(),
        store_dir.path(),
        &content_store,
        &metadata_db,
    )
    .unwrap();

    assert_eq!(second.total_files, 2);
    assert_eq!(second.unchanged_files, 2);
    assert_eq!(second.unique_blobs, 0);
    assert_eq!(second.duplicate_files, 0);
}

#[test]
fn rescan_reprocesses_file_with_changed_size() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::write(source_dir.path().join("a.txt"), b"short").unwrap();
    scan_directory(
        source_dir.path(),
        store_dir.path(),
        &content_store,
        &metadata_db,
    )
    .unwrap();

    let new_content = b"a much longer content string";
    fs::write(source_dir.path().join("a.txt"), new_content).unwrap();

    let second = scan_directory(
        source_dir.path(),
        store_dir.path(),
        &content_store,
        &metadata_db,
    )
    .unwrap();

    assert_eq!(second.unchanged_files, 0);
    assert_eq!(second.total_files, 1);

    let meta = metadata_db.get_file("/a.txt").unwrap().unwrap();
    assert_eq!(meta.original_size, new_content.len() as u64);
}

#[test]
fn rescan_reprocesses_when_blob_missing() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::write(source_dir.path().join("a.txt"), b"payload").unwrap();
    scan_directory(
        source_dir.path(),
        store_dir.path(),
        &content_store,
        &metadata_db,
    )
    .unwrap();

    let blobs_dir = store_dir.path().join("blobs");
    for entry in walkdir::WalkDir::new(&blobs_dir).follow_links(false) {
        let path = entry.unwrap().into_path();
        if path.is_file() {
            fs::remove_file(path).unwrap();
        }
    }

    let second = scan_directory(
        source_dir.path(),
        store_dir.path(),
        &content_store,
        &metadata_db,
    )
    .unwrap();

    assert_eq!(second.unchanged_files, 0);
    assert_eq!(second.unique_blobs, 1);

    let meta = metadata_db.get_file("/a.txt").unwrap().unwrap();
    let cid = cid_util::cid_from_bytes(&meta.cid).unwrap();
    assert!(content_store.exists(&cid));
}

#[test]
fn unchanged_file_metadata_detects_size_and_mtime_changes() {
    let (_source_dir, _store_dir, content_store, metadata_db) = setup_test_store();

    let data = b"deterministic payload";
    let cid = cid_util::compute_cid(data);
    content_store.store(&cid, data).unwrap();

    let meta = FileMetadata {
        cid: cid_util::cid_to_bytes(&cid),
        original_size: data.len() as u64,
        compressed_size: 0,
        modified: 1_000,
        created: 0,
        permissions: 0o644,
    };
    metadata_db
        .insert_file("/x.bin", &meta, &cid_util::cid_to_string(&cid))
        .unwrap();

    let size = data.len() as u64;
    assert!(unchanged_file_metadata(&metadata_db, &content_store, "/x.bin", size, 1_000).is_some());
    assert!(unchanged_file_metadata(&metadata_db, &content_store, "/x.bin", size, 2_000).is_none());
    assert!(
        unchanged_file_metadata(&metadata_db, &content_store, "/x.bin", size + 1, 1_000).is_none()
    );
    assert!(
        unchanged_file_metadata(&metadata_db, &content_store, "/missing", size, 1_000).is_none()
    );
}

#[test]
fn scan_without_prune_preserves_deleted_entries() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::write(source_dir.path().join("a.txt"), b"alpha").unwrap();
    fs::write(source_dir.path().join("b.txt"), b"beta").unwrap();
    scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions::default(),
        |_| {},
    )
    .unwrap();

    fs::remove_file(source_dir.path().join("b.txt")).unwrap();

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        ScanOptions::default(),
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.pruned_entries, 0);
    assert!(metadata_db.get_file("/repo/a.txt").unwrap().is_some());
    assert!(metadata_db.get_file("/repo/b.txt").unwrap().is_some());
}

#[test]
fn prune_removes_deleted_files() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::write(source_dir.path().join("a.txt"), b"alpha").unwrap();
    fs::write(source_dir.path().join("b.txt"), b"beta").unwrap();
    let opts = ScanOptions {
        prune_deleted: true,
        ..ScanOptions::default()
    };
    scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        opts.clone(),
        |_| {},
    )
    .unwrap();

    fs::remove_file(source_dir.path().join("b.txt")).unwrap();

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        opts,
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.pruned_entries, 1);
    assert!(metadata_db.get_file("/repo/a.txt").unwrap().is_some());
    assert!(metadata_db.get_file("/repo/b.txt").unwrap().is_none());

    let names: Vec<String> = metadata_db
        .list_dir("/repo")
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert!(names.contains(&"a.txt".to_string()));
    assert!(!names.contains(&"b.txt".to_string()));
}

#[test]
fn prune_removes_deleted_directory_and_children() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::create_dir_all(source_dir.path().join("sub")).unwrap();
    fs::write(source_dir.path().join("sub/inner.txt"), b"inner").unwrap();
    fs::write(source_dir.path().join("keep.txt"), b"keep").unwrap();
    let opts = ScanOptions {
        prune_deleted: true,
        ..ScanOptions::default()
    };
    scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        opts.clone(),
        |_| {},
    )
    .unwrap();
    assert!(metadata_db
        .get_file("/repo/sub/inner.txt")
        .unwrap()
        .is_some());

    fs::remove_dir_all(source_dir.path().join("sub")).unwrap();

    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/repo",
        store_dir.path(),
        &content_store,
        &metadata_db,
        opts,
        |_| {},
    )
    .unwrap();

    assert!(stats.pruned_entries >= 2);
    assert!(metadata_db
        .get_file("/repo/sub/inner.txt")
        .unwrap()
        .is_none());
    assert!(metadata_db.get_file("/repo/keep.txt").unwrap().is_some());

    let repo_names: Vec<String> = metadata_db
        .list_dir("/repo")
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert!(!repo_names.contains(&"sub".to_string()));
}

#[test]
fn prune_is_scoped_to_target_prefix() {
    let (source_dir, store_dir, content_store, metadata_db) = setup_test_store();

    fs::write(source_dir.path().join("a.txt"), b"a").unwrap();
    fs::write(source_dir.path().join("b.txt"), b"b").unwrap();
    let opts = ScanOptions {
        prune_deleted: true,
        ..ScanOptions::default()
    };
    scan_directory_into_with_options(
        source_dir.path(),
        "/one",
        store_dir.path(),
        &content_store,
        &metadata_db,
        opts.clone(),
        |_| {},
    )
    .unwrap();

    let other = TempDir::new().unwrap();
    fs::write(other.path().join("c.txt"), b"c").unwrap();
    scan_directory_into_with_options(
        other.path(),
        "/two",
        store_dir.path(),
        &content_store,
        &metadata_db,
        opts.clone(),
        |_| {},
    )
    .unwrap();

    fs::remove_file(source_dir.path().join("a.txt")).unwrap();
    let stats = scan_directory_into_with_options(
        source_dir.path(),
        "/one",
        store_dir.path(),
        &content_store,
        &metadata_db,
        opts,
        |_| {},
    )
    .unwrap();

    assert_eq!(stats.pruned_entries, 1);
    assert!(metadata_db.get_file("/one/a.txt").unwrap().is_none());
    assert!(metadata_db.get_file("/one/b.txt").unwrap().is_some());
    assert!(metadata_db.get_file("/two/c.txt").unwrap().is_some());
}
