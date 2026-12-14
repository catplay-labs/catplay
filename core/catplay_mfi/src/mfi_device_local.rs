use p256::{
    ecdsa::{Signature, SigningKey, signature::hazmat::PrehashSigner},
    pkcs8::DecodePrivateKey,
};

use crate::{MfiDevice, MfiI2cError, MfiResult};

/// Software MFi backend for a DER PKCS#7 certificate and a DER PKCS#8 P-256 key.
/// The certificate is returned verbatim; the challenge is a 32-byte SHA-256 digest.
pub struct MfiDeviceLocal {
    certificate: Vec<u8>,
    key: SigningKey,
}

impl MfiDeviceLocal {
    pub fn new(certificate_p7b: &[u8], identity_pk8: &[u8]) -> MfiResult<Self> {
        if certificate_p7b.is_empty() {
            return Err(MfiI2cError::UnexpectedSize(0));
        }

        let key = SigningKey::from_pkcs8_der(identity_pk8).map_err(|_| MfiI2cError::InvalidLocalKey)?;
        Ok(Self {
            certificate: certificate_p7b.to_vec(),
            key,
        })
    }
}

impl MfiDevice for MfiDeviceLocal {
    fn protocol_major(&self) -> MfiResult<u8> { Ok(3) }

    fn read_certificate(&self) -> MfiResult<Vec<u8>> {
        Ok(self.certificate.clone())
    }

    fn generate_challenge_response(&self, challenge: &[u8]) -> MfiResult<Vec<u8>> {
        if challenge.len() != 32 {
            return Err(MfiI2cError::InvalidChallengeSize(challenge.len()));
        }

        let signature: Signature = self
            .key
            .sign_prehash(challenge)
            .map_err(|_| MfiI2cError::LocalSigning)?;
        Ok(signature.to_bytes().to_vec())
    }
}

#[cfg(test)]
#[path = "../tests/unit/local.rs"]
mod tests;
