//! `RTCCertificate`: a key pair and a certificate that names nobody. The other side knows it by the
//! fingerprint in the session description.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::{EncodePrivateKey, EncodePublicKey};
use serde::{Deserialize, Serialize};

use crate::crypto::{random, sha256};
use crate::types::{Error, ErrorKind};

/// What browsers choose if the page does not say.
const USUAL_LIFE: Duration = Duration::from_secs(30 * 24 * 3600);
const LONGEST_LIFE: Duration = Duration::from_secs(365 * 24 * 3600);

/// An ECDSA key on P-256 with its certificate. Pages can keep it in a database, so it can be
/// serialized; the key is in it, so it must only go where the page's own data goes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Certificate {
    pub(crate) certificate: Vec<u8>,
    pub(crate) key: Vec<u8>,
    expires: SystemTime,
}

impl std::fmt::Debug for Certificate {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_tuple("Certificate")
            .field(&self.fingerprint())
            .finish()
    }
}

impl Certificate {
    /// `life` is the `expires` of `generateCertificate()`.
    pub fn generate(life: Option<Duration>) -> Result<Certificate, Error> {
        let expires = SystemTime::now() + life.unwrap_or(USUAL_LIFE).min(LONGEST_LIFE);
        let failed = || Error::new(ErrorKind::Operation, "no certificate could be made");
        let key = loop {
            // A number too large for the curve is as good as impossible.
            if let Ok(key) = SigningKey::from_slice(&random::<32>()) {
                break key;
            }
        };
        let public = key
            .verifying_key()
            .to_public_key_der()
            .map_err(|_| failed())?;
        let private = key.to_pkcs8_der().map_err(|_| failed())?;

        let mut serial = random::<16>();
        // Positive, and without a zero in front.
        serial[0] = serial[0] & 0x7f | 0x40;
        // ecdsa-with-SHA256
        let algorithm = der(0x30, &[&[6, 8, 0x2a, 0x86, 0x48, 0xce, 0x3d, 4, 3, 2]]);
        // commonName
        let name = der(
            0x30,
            &[&der(
                0x31,
                &[&der(0x30, &[&[6, 3, 0x55, 4, 3], &der(12, &[b"WebRTC"])])],
            )],
        );
        // Clocks may be a little off, so it starts yesterday.
        let start = SystemTime::now() - Duration::from_secs(24 * 3600);
        let to_sign = der(
            0x30,
            &[
                &[0xa0, 3, 2, 1, 2],
                &der(2, &[&serial]),
                &algorithm,
                &name,
                &der(0x30, &[&time(start), &time(expires)]),
                &name,
                public.as_bytes(),
            ],
        );
        let signature: Signature = key.sign(&to_sign);
        let signature = signature.to_der();
        let certificate = der(
            0x30,
            &[&to_sign, &algorithm, &der(3, &[&[0], signature.as_bytes()])],
        );
        Ok(Certificate {
            certificate,
            key: private.as_bytes().to_vec(),
            expires,
        })
    }

    pub fn expires(&self) -> SystemTime {
        self.expires
    }

    pub fn has_expired(&self) -> bool {
        self.expires <= SystemTime::now()
    }

    /// With SHA-256, in small letters as in `getFingerprints()`.
    pub fn fingerprint(&self) -> String {
        hex(&sha256(&self.certificate))
    }

    pub fn der(&self) -> &[u8] {
        &self.certificate
    }
}

fn hex(bytes: &[u8]) -> String {
    let bytes: Vec<_> = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    bytes.join(":")
}

fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let length: usize = parts.iter().map(|part| part.len()).sum();
    let mut out = vec![tag];
    match length {
        ..=0x7f => out.push(length as u8),
        0x80..=0xff => out.extend([0x81, length as u8]),
        _ => out.extend([0x82, (length >> 8) as u8, length as u8]),
    }
    parts.iter().for_each(|part| out.extend(*part));
    out
}

/// UTCTime until 2049 and GeneralizedTime after that, as RFC 5280 wants.
fn time(time: SystemTime) -> Vec<u8> {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (days, seconds) = (seconds / 86400, seconds % 86400);
    // From Howard Hinnant's `civil_from_days`, for days after 1970.
    let shifted = days + 719_468;
    let (era, day_of_era) = (shifted / 146_097, shifted % 146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    let rest = format!(
        "{month:02}{day:02}{:02}{:02}{:02}Z",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    );
    if year < 2050 {
        der(0x17, &[format!("{:02}{rest}", year % 100).as_bytes()])
    } else {
        der(0x18, &[format!("{year:04}{rest}").as_bytes()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_right() {
        let at = |seconds| time(UNIX_EPOCH + Duration::from_secs(seconds));
        assert_eq!(at(951_782_400)[2..], *b"000229000000Z");
        assert_eq!(at(1_798_761_599)[2..], *b"261231235959Z");
        assert_eq!(at(2_524_608_000)[2..], *b"20500101000000Z");
    }

    #[test]
    fn certificates_differ_and_expire() {
        let one = Certificate::generate(None).unwrap();
        let other = Certificate::generate(Some(Duration::ZERO)).unwrap();
        assert_ne!(one.fingerprint(), other.fingerprint());
        assert_eq!(one.fingerprint().len(), 95);
        assert!(!one.has_expired());
        assert!(other.has_expired());
    }
}
