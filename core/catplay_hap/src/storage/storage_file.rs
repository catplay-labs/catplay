extern crate std;

use alloc::{format, string::String, sync::Arc, vec::Vec};

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::Mutex,
};

use crate::Ed25519KeyPair;
use log::info;
use postcard::{
    de_flavors::{Flavor as _, Slice},
    ser_flavors::{ExtendFlavor, Flavor as _},
};
use uuid::Uuid;

use crate::{HomekitIdentity, HomekitStorageError, HomekitStorageRef};

use super::HomekitStorage;

#[derive(Clone)]
pub struct HomekitStorageFile {
    keypair: Option<Arc<Ed25519KeyPair>>,
    keypair_pkcs8: Vec<u8>,

    device_id: Uuid,
    paired: Arc<Mutex<HashMap<Uuid, [u8; 32]>>>,

    file_path: Option<String>,
}

fn read_length(input: &mut Slice<'_>) -> postcard::Result<usize> {
    let mut length = 0;
    for shift in (0..usize::BITS).step_by(7) {
        let byte = input.pop()?;
        let part = usize::from(byte & 0x7f);
        if part > (usize::MAX >> shift) {
            return Err(postcard::Error::DeserializeBadVarint);
        }
        length |= part << shift;
        if byte & 0x80 == 0 {
            return Ok(length);
        }
    }
    Err(postcard::Error::DeserializeBadVarint)
}

fn read_uuid(input: &mut Slice<'_>) -> postcard::Result<Uuid> {
    let len = read_length(input)?;
    Uuid::from_slice(input.try_take_n(len)?).map_err(|_| postcard::Error::DeserializeBadEncoding)
}

fn write_length(output: &mut ExtendFlavor<Vec<u8>>, mut len: usize) -> postcard::Result<()> {
    while len >= 128 {
        output.try_push((len as u8 & 0x7f) | 0x80)?;
        len >>= 7;
    }
    output.try_push(len as u8)
}

fn write_bytes(output: &mut ExtendFlavor<Vec<u8>>, bytes: &[u8]) -> postcard::Result<()> {
    write_length(output, bytes.len())?;
    output.try_extend(bytes)
}

impl HomekitIdentity for HomekitStorageFile {
    fn device_ed25519_keypair(&self) -> Arc<Ed25519KeyPair> {
        self.keypair.as_ref().cloned().unwrap()
    }

    fn device_id(&self) -> Uuid {
        self.device_id
    }
}

impl HomekitStorage for HomekitStorageFile {
    /// Find previously paired device (it's pubkey) by uuid
    fn find_paired_by_id(&self, id: &Uuid) -> Option<[u8; 32]> {
        let paired = self.paired.lock().unwrap();
        paired.get(id).cloned()
    }

    fn unpair(&self, id: &Uuid) -> Result<bool, HomekitStorageError> {
        let mut paired = self.paired.lock().unwrap();
        if !paired.contains_key(id) {
            return Ok(false);
        }
        let mut next = paired.clone();
        next.remove(id);
        self.persist(&next)?;
        *paired = next;
        Ok(true)
    }

    fn add_paired(&self, id: Uuid, key: [u8; 32]) -> Result<(), HomekitStorageError> {
        let mut paired = self.paired.lock().unwrap();
        if paired.get(&id) == Some(&key) {
            return Ok(());
        }
        let mut next = paired.clone();
        next.insert(id, key);
        self.persist(&next)?;
        *paired = next;
        Ok(())
    }

    fn paired_ids(&self) -> Vec<Uuid> {
        let paired = self.paired.lock().unwrap();
        paired.keys().copied().collect()
    }

    fn flush(&self) -> Result<(), HomekitStorageError> {
        self.persist(&self.paired.lock().unwrap())
    }
}

fn random_identity() -> (Uuid, Vec<u8>) {
    let uuid = Uuid::new_v4();
    let keypair_pkcs8 = Ed25519KeyPair::generate_pkcs8()
        .expect("failed to generate keypair")
        .as_ref()
        .to_vec();

    (uuid, keypair_pkcs8)
}

impl HomekitStorageFile {
    // The old Serde layout is a length-prefixed PKCS#8 blob, a binary UUID
    // encoded as length-prefixed bytes, then a map count and UUID/public-key
    // entries. Public keys are fixed arrays with no length prefix.
    fn decode(bytes: &[u8]) -> postcard::Result<Self> {
        let mut input = Slice::new(bytes);
        let keypair_len = read_length(&mut input)?;
        let keypair_pkcs8 = input.try_take_n(keypair_len)?.to_vec();
        let device_id = read_uuid(&mut input)?;
        let count = read_length(&mut input)?;
        let mut paired = HashMap::new();
        for _ in 0..count {
            let id = read_uuid(&mut input)?;
            let key = input.try_take_n(32)?.try_into().unwrap();
            paired.insert(id, key);
        }

        let rest = input.finalize()?;
        if !rest.is_empty() {
            return Err(postcard::Error::DeserializeBadEncoding);
        }

        Ok(Self {
            keypair: None,
            keypair_pkcs8,
            device_id,
            paired: Arc::new(Mutex::new(paired)),
            file_path: None,
        })
    }

    fn encode(&self, paired: &HashMap<Uuid, [u8; 32]>) -> postcard::Result<Vec<u8>> {
        let mut entries: Vec<(&Uuid, &[u8; 32])> = paired.iter().collect();
        entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        let mut output = ExtendFlavor::new(Vec::new());
        write_bytes(&mut output, &self.keypair_pkcs8)?;
        write_bytes(&mut output, self.device_id.as_bytes())?;
        write_length(&mut output, entries.len())?;
        for (id, key) in entries {
            write_bytes(&mut output, id.as_bytes())?;
            output.try_extend(key)?;
        }
        output.finalize()
    }

    pub fn memory() -> HomekitStorageRef {
        Self::random_identity(None)
    }

    fn random_identity(file_path: Option<&str>) -> HomekitStorageRef {
        let (device_id, keypair_pkcs8) = random_identity();
        let keypair = Ed25519KeyPair::from_pkcs8(&keypair_pkcs8).expect("failed to parse keypair");

        let me = HomekitStorageFile {
            keypair_pkcs8,
            keypair: Some(Arc::new(keypair)),
            device_id,
            paired: Arc::new(Mutex::new(HashMap::new())),
            file_path: file_path.map(|s| s.into()),
        };

        Arc::new(me)
    }

    pub fn file(file_path: &str) -> Result<HomekitStorageRef, HomekitStorageError> {
        Self::file_try(file_path)
    }

    pub fn file_try(file_path: &str) -> Result<HomekitStorageRef, HomekitStorageError> {
        let file = match File::open(file_path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                info!("Initializing a new HomeKit identity at {file_path}");
                let me = Self::random_identity(Some(file_path));
                me.flush()?;
                return Ok(me);
            }
            Err(error) => return Err(io::Error::new(error.kind(), format!("open HomeKit identity {file_path}: {error}")).into()),
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > MAX_IDENTITY_BYTES as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("HomeKit identity {file_path} is not a regular file within 64 KiB"),
            )
            .into());
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.take(MAX_IDENTITY_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_IDENTITY_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("HomeKit identity {file_path} exceeds 64 KiB")).into());
        }
        let mut data = Self::decode(&bytes).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("decode HomeKit identity {file_path}: {error}; existing identity kept"),
            )
        })?;
        data.file_path = Some(file_path.into());
        data.keypair = Some(Arc::new(Ed25519KeyPair::from_pkcs8(&data.keypair_pkcs8).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("parse HomeKit keypair {file_path}: {error:?}; existing identity kept"),
            )
        })?));
        Ok(Arc::new(data))
    }

    // Snapshot serialization never re-enters the paired mutex. Commit the in-memory
    // mutation only after this same-directory atomic replacement has succeeded.
    fn persist(&self, paired: &HashMap<Uuid, [u8; 32]>) -> Result<(), HomekitStorageError> {
        let Some(path) = &self.file_path else {
            return Ok(());
        };
        let bytes = self
            .encode(paired)
            .map_err(|error| io::Error::other(format!("encode HomeKit identity {path}: {error}")))?;
        if bytes.len() > MAX_IDENTITY_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("HomeKit identity {path} exceeds 64 KiB")).into());
        }
        match File::open(path) {
            Ok(file) => {
                let mut current = Vec::new();
                file.take(MAX_IDENTITY_BYTES as u64 + 1)
                    .read_to_end(&mut current)
                    .map_err(|error| io::Error::new(error.kind(), format!("read existing HomeKit identity {path}: {error}")))?;
                if current.len() > MAX_IDENTITY_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("existing HomeKit identity {path} exceeds 64 KiB; existing file kept"),
                    )
                    .into());
                }
                if current == bytes {
                    return Ok(());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                log::debug!("new HomeKit destination {path}: {error}");
            }
            Err(error) => return Err(io::Error::new(error.kind(), format!("read existing HomeKit identity {path}: {error}")).into()),
        }
        let path = Path::new(path);
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let temporary = parent.join(format!(".homekit-{}.tmp", Uuid::new_v4()));
        let directory = File::open(parent)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        let update = (|| -> io::Result<()> {
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&temporary, path)?;
            directory.sync_all()
        })();
        if let Err(error) = update {
            if let Err(cleanup) = fs::remove_file(&temporary) {
                log::warn!(
                    "remove HomeKit temporary {} after persistence failure: {cleanup:?}; original={error:?}",
                    temporary.display()
                );
            }
            return Err(io::Error::new(
                error.kind(),
                format!("atomically persist HomeKit identity {}: {error}", path.display()),
            )
            .into());
        }
        Ok(())
    }
}

const MAX_IDENTITY_BYTES: usize = 64 * 1024;

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    // Generated with the old HomekitStorageFile Serde derives and postcard::to_stdvec.
    // The identity uses a synthetic seed and the legacy explicit PKCS#8 public-key tag.
    const LEGACY_FILE: &[u8] = include_bytes!("../../tests/fixtures/homekit-storage-serde.postcard");
    const DEVICE_ID: Uuid = Uuid::from_u128(0x00112233_4455_4677_8899_aabbccddeeff);
    const PEER_ID: Uuid = Uuid::from_u128(0xfedcba98_7654_4321_8fed_cba987654321);

    #[derive(Serialize, Deserialize)]
    struct LegacyStorage {
        keypair_pkcs8: Vec<u8>,
        device_id: Uuid,
        paired: HashMap<Uuid, [u8; 32]>,
    }

    #[test]
    fn loads_and_preserves_a_file_written_by_serde() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("homekit.postcard");
        std::fs::write(&path, LEGACY_FILE).unwrap();
        let storage = HomekitStorageFile::file_try(path.to_str().unwrap()).unwrap();

        assert_eq!(storage.device_id(), DEVICE_ID);
        assert_eq!(
            storage.device_ed25519_keypair().public_key().as_ref(),
            Ed25519KeyPair::from_seed(&[7; 32]).public_key().as_ref(),
        );
        assert_eq!(storage.paired_ids(), [PEER_ID]);
        assert_eq!(storage.find_paired_by_id(&PEER_ID), Some(core::array::from_fn(|i| 255 - i as u8)));

        storage.flush().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), LEGACY_FILE);

        let new_peer = Uuid::from_u128(42);
        storage.add_paired(new_peer, [1; 32]).unwrap();
        assert!(storage.unpair(&PEER_ID).unwrap());

        let bytes = std::fs::read(&path).unwrap();
        let legacy: LegacyStorage = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(legacy.device_id, DEVICE_ID);
        assert_eq!(legacy.paired, HashMap::from([(new_peer, [1; 32])]));
    }

    #[test]
    fn reads_and_writes_multibyte_pair_counts() {
        let mut legacy: LegacyStorage = postcard::from_bytes(LEGACY_FILE).unwrap();
        legacy
            .paired
            .extend((0..127).map(|id| (Uuid::from_u128(id), [id as u8; 32])));
        let bytes = postcard::to_extend(&legacy, Vec::new()).unwrap();

        let storage = HomekitStorageFile::decode(&bytes).unwrap();
        let paired = storage.paired.lock().unwrap();
        assert_eq!(*paired, legacy.paired);
        let encoded = storage.encode(&paired).unwrap();
        let reread: LegacyStorage = postcard::from_bytes(&encoded).unwrap();
        assert_eq!(reread.paired, legacy.paired);
    }

    #[test]
    fn rejects_truncated_data_and_overflowing_lengths() {
        for len in 0..LEGACY_FILE.len() {
            assert!(HomekitStorageFile::decode(&LEGACY_FILE[..len]).is_err());
        }
        let oversized = [0xff; (usize::BITS as usize).div_ceil(7)];
        assert!(matches!(
            HomekitStorageFile::decode(&oversized),
            Err(postcard::Error::DeserializeBadVarint)
        ));
    }
}

#[cfg(test)]
#[path = "../../tests/unit/storage_file.rs"]
mod unit_tests;
