use super::*;

use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
};
#[path = "wireless_fixture.rs"]
mod fixture;
use fixture::Temporary;

fn open(path: &std::path::Path, _ram_only: bool) -> Result<HomekitStorageRef, HomekitStorageError> {
    HomekitStorageFile::file(path.to_str().unwrap())
}
#[test]
fn homekit_reloads_identity_and_keys_without_idle_writes() {
    let dir = Temporary::new();
    let file = dir.file("hap.bin");
    let storage = open(&file, false).unwrap();
    let id = storage.device_id();
    let public = storage.public_key_as_hex();
    let peer = Uuid::new_v4();
    storage.add_paired(peer, [1; 32]).unwrap();
    let before = fs::metadata(&file).unwrap();
    storage.add_paired(peer, [1; 32]).unwrap();
    storage.flush().unwrap();
    let reload = open(&file, false).unwrap();
    assert_eq!(reload.device_id(), id);
    assert_eq!(reload.public_key_as_hex(), public);
    assert_eq!(reload.find_paired_by_id(&peer), Some([1; 32]));
    let after = fs::metadata(&file).unwrap();
    assert_eq!(
        (
            before.ino(),
            before.mtime(),
            before.mtime_nsec(),
            before.ctime(),
            before.ctime_nsec()
        ),
        (after.ino(), after.mtime(), after.mtime_nsec(), after.ctime(), after.ctime_nsec())
    );
}
#[test]
fn phase2_postcard_identity_migrates_and_remains_readable_upstream() {
    let dir = Temporary::new();
    let file = dir.file("phase2.bin");
    let legacy = HomekitStorageFile::file_try(file.to_str().unwrap()).unwrap();
    let peer = Uuid::new_v4();
    let second = Uuid::new_v4();
    legacy.add_paired(peer, [7; 32]).unwrap();
    legacy.add_paired(second, [8; 32]).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let before = fs::read(&file).unwrap();
    let atomic = open(&file, false).unwrap();
    assert_eq!(atomic.device_id(), legacy.device_id());
    assert_eq!(atomic.public_key_as_hex(), legacy.public_key_as_hex());
    assert_eq!(atomic.find_paired_by_id(&peer), Some([7; 32]));
    assert_eq!(fs::read(&file).unwrap(), before);
    atomic.unpair(&second).unwrap();
    let legacy_reload = HomekitStorageFile::file_try(file.to_str().unwrap()).unwrap();
    assert_eq!(legacy_reload.device_id(), atomic.device_id());
    assert_eq!(legacy_reload.find_paired_by_id(&peer), Some([7; 32]));
    assert_eq!(legacy_reload.find_paired_by_id(&second), None);
}
#[test]
fn homekit_unpair_returns_without_reentering_flush_lock() {
    let dir = Temporary::new();
    let file = dir.file("hap.bin");
    let storage = open(&file, false).unwrap();
    let peer = Uuid::new_v4();
    storage.add_paired(peer, [2; 32]).unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        send.send(storage.unpair(&peer)).unwrap();
    });
    assert!(
        receive
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("unpair must not deadlock")
            .unwrap()
    );
    let reload = open(&file, false).unwrap();
    assert!(reload.paired_ids().is_empty());
    let before = fs::metadata(&file).unwrap().ino();
    assert!(!reload.unpair(&peer).unwrap());
    assert_eq!(fs::metadata(&file).unwrap().ino(), before);
}
#[test]
fn corrupted_or_empty_homekit_identity_is_preserved_and_reported() {
    let dir = Temporary::new();
    let file = dir.file("hap.bin");
    for bytes in [b"invalid".as_slice(), b"".as_slice()] {
        fs::write(&file, bytes).unwrap();
        assert!(open(&file, false).is_err());
        assert_eq!(fs::read(&file).unwrap(), bytes);
    }
    let storage = open(&dir.file("valid"), false).unwrap();
    storage.flush().unwrap();
    let mut bytes = fs::read(dir.file("valid")).unwrap();
    bytes.push(1);
    fs::write(&file, &bytes).unwrap();
    assert!(open(&file, false).is_err());
    assert_eq!(fs::read(&file).unwrap(), bytes);
}
#[test]
fn failed_homekit_save_keeps_cached_pairing_state() {
    let dir = Temporary::new();
    let file = dir.file("hap.bin");
    let storage = open(&file, false).unwrap();
    let peer = Uuid::new_v4();
    storage.add_paired(peer, [3; 32]).unwrap();
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    assert!(storage.unpair(&peer).is_err());
    assert_eq!(storage.find_paired_by_id(&peer), Some([3; 32]));
    let new_peer = Uuid::new_v4();
    assert!(storage.add_paired(new_peer, [4; 32]).is_err());
    assert_eq!(storage.find_paired_by_id(&new_peer), None);
}

#[test]
fn oversized_external_replacement_is_not_read_unbounded_or_overwritten() {
    let dir = Temporary::new();
    let file = dir.file("hap.bin");
    let storage = open(&file, false).unwrap();
    let peer = Uuid::new_v4();
    fs::write(&file, vec![0u8; MAX_IDENTITY_BYTES + 1]).unwrap();
    assert!(storage.add_paired(peer, [8; 32]).is_err());
    assert_eq!(storage.find_paired_by_id(&peer), None);
    assert_eq!(fs::metadata(&file).unwrap().len(), (MAX_IDENTITY_BYTES + 1) as u64);
}
