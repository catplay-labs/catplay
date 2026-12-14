extern crate std;

use alloc::{format, string::String, sync::Arc, vec::Vec};

use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::Mutex,
};

use log::info;
use ring::{rand::SystemRandom, signature::Ed25519KeyPair};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{HomekitIdentity, HomekitStorageError, HomekitStorageRef};

use super::HomekitStorage;

#[derive(Serialize, Deserialize, Clone)]
pub struct HomekitStorageFile {
    #[serde(skip)]
    keypair: Option<Arc<Ed25519KeyPair>>,
    keypair_pkcs8: Vec<u8>,

    device_id: Uuid,
    paired: Arc<Mutex<HashMap<Uuid, [u8; 32]>>>,

    #[serde(skip)]
    file_path: Option<String>,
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
    let rng = SystemRandom::new();

    let uuid = Uuid::new_v4();
    let keypair_pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
        .expect("failed to generate keypair")
        .as_ref()
        .to_vec();

    (uuid, keypair_pkcs8)
}

impl HomekitStorageFile {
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
        let mut file = match File::open(file_path) {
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
        let (mut data, rest): (HomekitStorageFile, _) = postcard::take_from_bytes(&bytes).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("decode HomeKit identity {file_path}: {error}; existing identity kept"),
            )
        })?;
        if !rest.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("HomeKit identity {file_path} contains trailing bytes; existing identity kept"),
            )
            .into());
        }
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
        #[derive(Serialize)]
        struct Snapshot<'a> {
            keypair_pkcs8: &'a [u8],
            device_id: Uuid,
            paired: BTreeMap<Uuid, [u8; 32]>,
        }
        let snapshot = Snapshot {
            keypair_pkcs8: &self.keypair_pkcs8,
            device_id: self.device_id,
            paired: paired.iter().map(|(id, key)| (*id, *key)).collect(),
        };
        let bytes = postcard::to_stdvec(&snapshot).map_err(|error| io::Error::other(format!("encode HomeKit identity {path}: {error}")))?;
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
#[path = "../../tests/unit/storage_file.rs"]
mod tests;
