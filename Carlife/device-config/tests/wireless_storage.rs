use super::*;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
#[path = "wireless_fixture.rs"]
mod fixture;
use fixture::Temporary;

#[test]
fn atomic_storage_replaces_changes_and_leaves_unchanged_inode_and_times() {
    let dir = Temporary::new();
    let file = dir.file("persist/identity");
    assert!(atomic_write_if_changed(&file, b"identity-one", false).unwrap());
    let original = fs::metadata(&file).unwrap();
    let parent = fs::metadata(file.parent().unwrap()).unwrap();
    assert_eq!(original.permissions().mode() & 0o777, 0o600);
    assert_eq!(parent.permissions().mode() & 0o777, 0o700);
    assert!(!atomic_write_if_changed(&file, b"identity-one", false).unwrap());
    let unchanged = fs::metadata(&file).unwrap();
    let parent_after = fs::metadata(file.parent().unwrap()).unwrap();
    assert_eq!(
        (
            original.ino(),
            original.mtime(),
            original.mtime_nsec(),
            original.ctime(),
            original.ctime_nsec()
        ),
        (
            unchanged.ino(),
            unchanged.mtime(),
            unchanged.mtime_nsec(),
            unchanged.ctime(),
            unchanged.ctime_nsec()
        )
    );
    assert_eq!(
        (parent.mtime(), parent.mtime_nsec(), parent.ctime(), parent.ctime_nsec()),
        (
            parent_after.mtime(),
            parent_after.mtime_nsec(),
            parent_after.ctime(),
            parent_after.ctime_nsec()
        )
    );
    assert!(atomic_write_if_changed(&file, b"identity-two", false).unwrap());
    assert_eq!(fs::read(&file).unwrap(), b"identity-two");
    assert_ne!(original.ino(), fs::metadata(&file).unwrap().ino());
    assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
}
#[test]
fn ram_guard_rejects_escape_and_symlinked_parent_before_creation() {
    let dir = Temporary::new();
    let outside = Path::new("/var").join(format!("must-not-create-{}", uuid::Uuid::new_v4()));
    assert!(atomic_write_if_changed(&outside.join("key"), b"secret", true).is_err());
    assert!(!outside.exists());
    symlink(Path::new("/var"), dir.file("escaped")).unwrap();
    let through_link = dir
        .file("escaped")
        .join(outside.file_name().unwrap())
        .join("key");
    assert!(atomic_write_if_changed(&through_link, b"secret", true).is_err());
    assert!(!outside.exists());
    assert!(validate_path(Path::new("/tmp/a/../b"), true).is_err());
    assert!(validate_path(Path::new("relative/key"), true).is_err());
}
#[test]
fn final_symlink_and_nonregular_file_are_errors_and_preserve_target() {
    let dir = Temporary::new();
    let target = dir.file("target");
    fs::write(&target, b"original").unwrap();
    let link = dir.file("link");
    symlink(&target, &link).unwrap();
    assert!(atomic_write_if_changed(&link, b"changed", false).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"original");
    let destination = dir.file("directory");
    fs::create_dir(&destination).unwrap();
    assert!(atomic_write_if_changed(&destination, b"changed", false).is_err());
    assert!(destination.is_dir());
}
#[test]
fn missing_read_and_oversized_or_corrupt_read_are_distinct() {
    let dir = Temporary::new();
    let file = dir.file("key");
    assert!(read_if_exists(&file, false, 8).unwrap().is_none());
    fs::write(&file, b"too large").unwrap();
    assert!(read_if_exists(&file, false, 8).is_err());
    assert_eq!(fs::read(&file).unwrap(), b"too large");
}
#[test]
fn ram_only_acceptance_matches_host_boundary() {
    let dir = Temporary::new();
    let file = dir.file("ram-key");
    #[cfg(not(target_os = "linux"))]
    assert!(atomic_write_if_changed(&file, b"ram", true).unwrap());
    #[cfg(target_os = "linux")]
    {
        let directory = File::open(&dir.0).unwrap();
        if check_ram(&directory).is_ok() {
            assert!(atomic_write_if_changed(&file, b"ram", true).unwrap());
        } else {
            assert!(atomic_write_if_changed(&file, b"ram", true).is_err());
            assert!(!file.exists());
        }
    }
}
