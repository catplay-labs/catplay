#[derive(Default, Clone, Copy)]
pub struct HomeKitChaChaNonce(pub u64);

#[allow(unused)]
pub type HomeKitChaChaKey = [u8; 32];

impl HomeKitChaChaNonce {
    pub fn advance(&mut self) -> Result<Self, HomeKitCipherError> {
        let prev = self.0;
        self.0 += 1;
        Ok(Self(prev))
    }
}

impl From<HomeKitChaChaNonce> for u64 {
    fn from(value: HomeKitChaChaNonce) -> Self {
        value.0
    }
}

#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq)]
pub enum HomeKitCipherError {
    #[error("unspecified")]
    Unspecified,
    #[error("invalid signature")]
    InvalidSignature,
    #[error("crypto payload too small")]
    PayloadTooSmall,
    #[error("unexpected decrypted length")]
    UnexpectedDecryptedLength,
    #[error("AES-128-CBC requires data length divisible by 16")]
    AesCbcBadBlock,
}

/// Logical payload bytes for one prefetch target (header/tag and block padding excluded).
pub type ChaChaPrefetchStats = crate::prefetch::PrefetchStats;
pub type ChaChaPrefetchStatus = crate::prefetch::PrefetchStatus;

pub(super) fn nonce_to_bytes(nonce: u64) -> [u8; 12] {
    let mut out = [0u8; 12];
    out[4..].copy_from_slice(&nonce.to_le_bytes());
    out
}

pub(super) fn tag_matches(tag: &[u8; 16], expected: &[u8; 16]) -> bool {
    use subtle::ConstantTimeEq;

    u128::from_le_bytes(*tag)
        .ct_eq(&u128::from_le_bytes(*expected))
        .into()
}
