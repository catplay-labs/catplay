//! Adapter for the RustCrypto `srp` crate.

use super::{Client as ClientTrait, Result, Server as ServerTrait, SmallVec, hash_public_ephemerals, pad_public_ephemeral};
use crate::RingSha512;
use ::srp::{
    AuthError, Group,
    bigint::{BoxedUint, Resize},
    groups::G3072,
    utils::compute_k,
};

type InnerClient = ::srp::Client<G3072, RingSha512>;
type InnerServer = ::srp::Server<G3072, RingSha512>;

#[derive(Default)]
pub struct Client {
    inner: InnerClient,
}

#[derive(Default)]
pub struct Server {
    inner: InnerServer,
}

impl Client {
    pub fn new() -> Self {
        Self { inner: InnerClient::new() }
    }
}

impl Server {
    pub fn new() -> Self {
        Self { inner: InnerServer::new() }
    }
}

// The crate's high-level reply methods hash trimmed public values for u.
// Use its SRP arithmetic with our padded transcript for HAP interoperability.
fn public_value(bytes: &[u8], name: &'static str) -> Result<BoxedUint> {
    let value = BoxedUint::from_be_slice_vartime(bytes);
    let group = G3072::generator();
    let n = group.params().modulus().as_nz_ref();
    if (value.clone().resize(n.bits_precision()) % n)
        .is_zero()
        .into()
    {
        return Err(AuthError::IllegalParameter { name }.into());
    }
    Ok(value)
}

impl ClientTrait for Client {
    fn compute_verifier(&self, username: &[u8], password: &[u8], salt: &[u8]) -> Result<SmallVec<384>> {
        Ok(SmallVec::try_from_slice(&self.inner.compute_verifier(username, password, salt))?)
    }

    fn compute_public_ephemeral(&self, a: &[u8; 64]) -> Result<[u8; 384]> {
        Ok(pad_public_ephemeral(&self.inner.compute_public_ephemeral(a)))
    }

    fn process_reply(&self, a: &[u8; 64], username: &[u8], password: &[u8], salt: &[u8], b_pub: &[u8]) -> Result<SmallVec<384>> {
        let b_pub_value = public_value(b_pub, "b_pub")?;
        let a_pub = <Self as ClientTrait>::compute_public_ephemeral(self, a)?;
        let u = BoxedUint::from_be_slice_vartime(&hash_public_ephemerals(&a_pub, b_pub));
        let k = compute_k::<RingSha512>(&G3072::generator());
        let identity = InnerClient::compute_identity_hash(username, password);
        let x = InnerClient::compute_x(&identity, salt);
        Ok(SmallVec::try_from_slice(
            &self
                .inner
                .compute_premaster_secret(&b_pub_value, &k, &x, &BoxedUint::from_be_slice_vartime(a), &u)
                .to_be_bytes_trimmed_vartime(),
        )?)
    }
}

impl ServerTrait for Server {
    fn compute_public_ephemeral(&self, b: &[u8; 64], verifier: &[u8]) -> Result<[u8; 384]> {
        Ok(pad_public_ephemeral(&self.inner.compute_public_ephemeral(b, verifier)))
    }

    fn process_reply_legacy(&self, b: &[u8; 64], verifier: &[u8], a_pub: &[u8], b_pub: Option<&[u8]>) -> Result<SmallVec<384>> {
        let a_pub_value = public_value(a_pub, "a_pub")?;
        let computed;
        let b_pub = match b_pub {
            Some(public) => public,
            None => {
                computed = <Self as ServerTrait>::compute_public_ephemeral(self, b, verifier)?;
                &computed
            }
        };
        let u = BoxedUint::from_be_slice_vartime(&hash_public_ephemerals(a_pub, b_pub));
        Ok(SmallVec::try_from_slice(
            &self
                .inner
                .compute_premaster_secret(
                    &a_pub_value,
                    &BoxedUint::from_be_slice_vartime(verifier),
                    &u,
                    &BoxedUint::from_be_slice_vartime(b),
                )
                .to_be_bytes_trimmed_vartime(),
        )?)
    }
}
