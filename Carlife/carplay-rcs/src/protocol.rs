// Protocol reference: DiPlay bf1238ee49dde1f23dd0b8ced1f46893107095f8,
// shared/.../airplay/{IapTunnel,CarPlayMediaEngine}.kt (GPL-3.0).
// See Carlife/carplay-rcs/NOTICE.md for provenance.
use ring::{
    aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey},
    hkdf::{HKDF_SHA512, Salt},
};
use tokio::io::{AsyncRead, AsyncReadExt};

pub const IAP_DATASTREAM_UUID: &str = "E9459FD0-BCAD-4C45-820F-1E72447EF2F2";
pub const PACKAGE_HEADER_LEN: usize = 32;
pub const MAX_PACKAGE: usize = 64 * 1024;
pub const MSG_TYPE_COMM: u32 = 0x636f_6d6d;
pub const MAX_RECORD_PLAINTEXT: usize = u16::MAX as usize;
const TAG_LEN: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum RcsError {
    #[error("RCS {operation}: {source}")]
    Io {
        operation: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("RCS HKDF-SHA512 derivation failed")]
    Hkdf,
    #[error("RCS record {counter} failed ChaCha20-Poly1305 authentication")]
    Authentication { counter: u64 },
    #[error("RCS record counter exhausted")]
    CounterExhausted,
    #[error("RCS APTransportPackage size {size} is outside {PACKAGE_HEADER_LEN}..={MAX_PACKAGE}")]
    PackageLength { size: usize },
    #[error("RCS EOF with {buffered} bytes of an incomplete APTransportPackage")]
    TruncatedPackage { buffered: usize },
    #[error("RCS peer did not connect within 15 seconds")]
    ConnectTimeout,
    #[error("RCS peer closed the data socket")]
    PeerEof,
    #[error("RCS receiver was closed while delivering {operation}")]
    ReceiverClosed { operation: &'static str },
    #[error("RCS worker failed: {0}")]
    Worker(#[source] tokio::task::JoinError),
}

pub fn io_error(operation: &'static str, source: std::io::Error) -> RcsError {
    RcsError::Io { operation, source }
}

pub fn derive_read_key(shared_secret: &[u8; 32], seed: u64) -> Result<[u8; 32], RcsError> {
    // The signed plist integer contains an unsigned 64-bit seed on the wire.
    let salt = format!("DataStream-Salt{seed}");
    let prk = Salt::new(HKDF_SHA512, salt.as_bytes()).extract(shared_secret);
    let info = [b"DataStream-Output-Encryption-Key".as_slice()];
    let mut key = [0; 32];
    prk.expand(&info, &CHACHA20_POLY1305)
        .map_err(|_| RcsError::Hkdf)?
        .fill(&mut key)
        .map_err(|_| RcsError::Hkdf)?;
    Ok(key)
}

pub struct RecordReader {
    cipher: LessSafeKey,
    next_counter: Option<u64>,
    // One authenticated record, at most 65,535 payload bytes + 16 tag bytes.
    record: Vec<u8>,
}

impl RecordReader {
    pub fn new(key: [u8; 32]) -> Self {
        Self {
            cipher: LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &key).unwrap()),
            next_counter: Some(0),
            record: Vec::new(),
        }
    }

    pub async fn read<'a>(&'a mut self, source: &mut (impl AsyncRead + Unpin)) -> Result<Option<&'a [u8]>, RcsError> {
        let mut header = [0; 2];
        if source
            .read(&mut header[..1])
            .await
            .map_err(|e| io_error("read record header", e))?
            == 0
        {
            return Ok(None);
        }
        source
            .read_exact(&mut header[1..])
            .await
            .map_err(|e| io_error("finish record header", e))?;
        let length = u16::from_le_bytes(header) as usize;
        debug_assert!(length <= MAX_RECORD_PLAINTEXT);
        self.record
            .reserve_exact((length + TAG_LEN).saturating_sub(self.record.len()));
        self.record.resize(length + TAG_LEN, 0);
        source
            .read_exact(&mut self.record)
            .await
            .map_err(|e| io_error("read record ciphertext/tag", e))?;
        let counter = self.next_counter.ok_or(RcsError::CounterExhausted)?;
        let mut nonce = [0; 12];
        nonce[4..].copy_from_slice(&counter.to_le_bytes());
        let plaintext = self
            .cipher
            .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(header), &mut self.record)
            .map_err(|_| RcsError::Authentication { counter })?;
        self.next_counter = counter.checked_add(1);
        Ok(Some(plaintext))
    }
}

#[derive(Default)]
pub struct PackageDecoder {
    package: Vec<u8>,
    expected_size: Option<usize>,
}

impl PackageDecoder {
    /// Consume at most one package, retaining partial headers/bodies across records.
    pub fn next(&mut self, input: &mut &[u8]) -> Result<Option<(u32, Vec<u8>)>, RcsError> {
        if self.expected_size.is_none() {
            let count = (PACKAGE_HEADER_LEN - self.package.len()).min(input.len());
            self.package.extend_from_slice(&input[..count]);
            *input = &input[count..];
            if self.package.len() < PACKAGE_HEADER_LEN {
                return Ok(None);
            }
            let size = u32::from_be_bytes(self.package[..4].try_into().unwrap()) as usize;
            if !(PACKAGE_HEADER_LEN..=MAX_PACKAGE).contains(&size) {
                return Err(RcsError::PackageLength { size });
            }
            self.package.reserve_exact(size - self.package.len());
            self.expected_size = Some(size);
        }
        let size = self.expected_size.unwrap();
        let count = (size - self.package.len()).min(input.len());
        self.package.extend_from_slice(&input[..count]);
        *input = &input[count..];
        if self.package.len() != size {
            return Ok(None);
        }
        let message_type = u32::from_be_bytes(self.package[16..20].try_into().unwrap());
        let mut package = std::mem::take(&mut self.package);
        self.expected_size = None;
        package.drain(..PACKAGE_HEADER_LEN);
        Ok(Some((message_type, package)))
    }

    pub fn finish(&self) -> Result<(), RcsError> {
        if self.package.is_empty() {
            Ok(())
        } else {
            Err(RcsError::TruncatedPackage {
                buffered: self.package.len(),
            })
        }
    }
}
