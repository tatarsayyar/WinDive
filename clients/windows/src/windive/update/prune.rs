//! Regression checks: no startup or cancellation cleanup in the profile,
//! model store, rollback directory, or durable update cache.
use super::{Prepared, cache};
use std::fs;

#[test]
fn failed_staging_leaves_durable_objects_untouched() {
    let profile = crate::runtime_tmp::Run::new().unwrap();
    let root = profile.path();
    let dir = root.join("Updates");
    fs::create_dir(&dir).unwrap();
    let old = dir.join("123.123456789.part");
    let previous = root.join("WinDive.1.0.1.previous");
    let id = "a".repeat(64);
    let bundle = dir.join(format!("{id}.bundle"));
    for p in [&old, &previous] {
        fs::write(p, b"fixture").unwrap();
    }
    let mut blob = Prepared {
        version: "2.0.0".into(),
        bytes: b"MZtest".to_vec(),
        original: id,
        hash: "b".repeat(64),
        automatic: false,
        cached: false,
    };
    assert_eq!(
        cache::save(root, b"test", &blob, || true).unwrap_err().kind(),
        std::io::ErrorKind::Interrupted
    );
    assert!(!bundle.exists());
    fs::write(&bundle, b"fixture").unwrap();
    assert!(cache::save(root, b"test", &blob, || false).is_err());
    blob.original = "../escape".to_owned();
    assert!(cache::save(root, b"test", &blob, || false).is_err());
    for p in [old, previous, bundle] {
        assert_eq!(fs::read(p).unwrap(), b"fixture");
    }
    assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
}

#[test]
fn update_marker_is_never_written_through_foreign_data() {
    let profile = crate::runtime_tmp::Run::new().unwrap();
    let root = profile.path();
    let marker = root.join("updates.checked");
    cache::mark_checked(root, "1.0.0").unwrap();
    cache::mark_checked(root, "2.0.0").unwrap();
    assert_eq!(fs::read(&marker).unwrap(), b"2.0.0");
    fs::write(&marker, b"other").unwrap();
    assert!(cache::mark_checked(root, "2.1.0").is_err());
    assert_eq!(fs::read(marker).unwrap(), b"other");
}
