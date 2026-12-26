//! A silent PC takes a new version only from a PC to which it belongs, and
//! checks that where the network and the commands of others cannot reach.
use anyhow::{anyhow, Result};
use ring::{
    rand::SystemRandom,
    signature::{EcdsaKeyPair, ECDSA_P256_SHA256_ASN1_SIGNING},
};
use rustls::pki_types::CertificateDer;
use usync_core::{identity::Identity, protocol::Signed, Fingerprint};

fn message(version: &str, file: &[u8]) -> Vec<u8> {
    [b"UltraSync update\0", version.as_bytes(), b"\0", blake3::hash(file).as_bytes()].concat()
}

pub fn sign(me: &Identity, version: &str, file: &[u8]) -> Result<Signed> {
    let random = SystemRandom::new();
    let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &me.key_der, &random).map_err(|e| anyhow!("own key: {e}"))?;
    let signature = key.sign(&random, &message(version, file)).map_err(|_| anyhow!("signing failed"))?.as_ref().to_vec();
    Ok(Signed { version: version.into(), certificate: me.cert_der.clone(), signature })
}

/// Who wants exactly this file to run as this version.
pub fn signer(s: &Signed, file: &[u8]) -> Result<Fingerprint> {
    let der = CertificateDer::from(s.certificate.as_slice());
    let cert = webpki::EndEntityCert::try_from(&der).map_err(|e| anyhow!("bad certificate: {e}"))?;
    cert.verify_signature(webpki::ring::ECDSA_P256_SHA256, &message(&s.version, file), &s.signature).map_err(|e| anyhow!("bad signature: {e}"))?;
    Ok(Fingerprint::of(&s.certificate))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_owner_can_sign_and_nothing_can_be_changed() {
        let (me, other) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let good = sign(&me, "1.2.3", b"program").unwrap();
        assert_eq!(signer(&good, b"program").unwrap(), me.fingerprint());
        assert!(signer(&good, b"other program").is_err());
        assert!(signer(&Signed { version: "9.9.9".into(), ..good.clone() }, b"program").is_err());
        // Someone else's signature under my certificate, and the other way round.
        let theirs = sign(&other, "1.2.3", b"program").unwrap();
        assert!(signer(&Signed { signature: theirs.signature.clone(), ..good.clone() }, b"program").is_err());
        assert_eq!(signer(&theirs, b"program").unwrap(), other.fingerprint());
        assert!(signer(&Signed { certificate: vec![1, 2, 3], ..good }, b"program").is_err());
    }
}
