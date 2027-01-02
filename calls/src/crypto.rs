//! The cryptography that `str0m` asks for, all of it from RustCrypto. The crate it offers for this
//! would bring AWS-LC, which is C.

use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use aes::cipher::{Array, BlockCipherEncrypt};
use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Nonce, Tag};
use ctr::cipher::{KeyIvInit, StreamCipher};
use hmac::{Hmac, Mac};
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use str0m::config::{CryptoProvider, DtlsCert, DtlsVersion};
use str0m::crypto::dtls::{DtlsImplError, DtlsInstance, DtlsOutput, DtlsProvider, ProtocolVersion};
use str0m::crypto::{
    AeadAes128Gcm, AeadAes128GcmCipher, AeadAes256Gcm, AeadAes256GcmCipher, Aes128CmSha1_80Cipher,
    CryptoError, Sha1HmacProvider, Sha1Provider, Sha256Provider, SrtpProvider,
    SupportedAeadAes128Gcm, SupportedAeadAes256Gcm, SupportedAes128CmSha1_80,
};

pub fn provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    PROVIDER
        .get_or_init(|| {
            Arc::new(CryptoProvider {
                srtp_provider: &Srtp,
                sha1_hmac_provider: &Hash,
                sha1_provider: &Hash,
                sha256_provider: &Hash,
                dtls_provider: &Dtls,
            })
        })
        .clone()
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    // Without it, keys could be guessed. Nothing sensible can go on.
    getrandom::fill(&mut bytes).expect("the system gives random numbers");
    bytes
}

pub fn random_u32() -> u32 {
    u32::from_be_bytes(random())
}

/// Characters that ICE allows in names and passwords.
pub fn random_text(length: usize) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let letter = |byte: u8| char::from(LETTERS[usize::from(byte % 64)]);
    (0..length).map(|_| letter(random::<1>()[0])).collect()
}

pub fn hmac_sha1(key: &[u8], parts: &[&[u8]]) -> [u8; 20] {
    let mut mac = Hmac::<Sha1>::new_from_slice(key).expect("HMAC takes keys of any length");
    parts.iter().for_each(|part| mac.update(part));
    mac.finalize().into_bytes().into()
}

pub fn same_in_constant_time(one: &[u8], other: &[u8]) -> bool {
    one.len() == other.len() && one.iter().zip(other).fold(0, |all, (a, b)| all | (a ^ b)) == 0
}

/// The key that a TURN server makes of a name and a password.
pub fn turn_key(name: &str, realm: &str, password: &str) -> [u8; 16] {
    Md5::digest(format!("{name}:{realm}:{password}")).into()
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

#[derive(Debug)]
struct Hash;

impl Sha1Provider for Hash {
    fn sha1(&self, data: &[u8]) -> [u8; 20] {
        Sha1::digest(data).into()
    }
}

impl Sha1HmacProvider for Hash {
    fn sha1_hmac(&self, key: &[u8], payloads: &[&[u8]]) -> [u8; 20] {
        hmac_sha1(key, payloads)
    }
}

impl Sha256Provider for Hash {
    fn sha256(&self, data: &[u8]) -> [u8; 32] {
        sha256(data)
    }
}

#[derive(Debug)]
struct Srtp;

impl SrtpProvider for Srtp {
    fn aes_128_cm_sha1_80(&self) -> &'static dyn SupportedAes128CmSha1_80 {
        &Srtp
    }

    fn aead_aes_128_gcm(&self) -> &'static dyn SupportedAeadAes128Gcm {
        &Srtp
    }

    fn aead_aes_256_gcm(&self) -> &'static dyn SupportedAeadAes256Gcm {
        &Srtp
    }

    fn srtp_aes_128_ecb_round(&self, key: &[u8], input: &[u8], output: &mut [u8]) {
        ecb_round::<aes::Aes128>(key, input, output);
    }

    fn srtp_aes_256_ecb_round(&self, key: &[u8], input: &[u8], output: &mut [u8]) {
        ecb_round::<aes::Aes256>(key, input, output);
    }
}

/// One block, and one of padding after it, which is what `str0m` expects.
fn ecb_round<C>(key: &[u8], input: &[u8], output: &mut [u8])
where
    C: BlockCipherEncrypt + aes::cipher::KeyInit,
{
    let cipher = C::new_from_slice(key).expect("a key of the right length");
    for (block, from) in output
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .zip([input, &[16; 16]])
    {
        block.copy_from_slice(from);
        cipher.encrypt_block(block.as_mut_slice().try_into().expect("16 bytes"));
    }
}

impl SupportedAes128CmSha1_80 for Srtp {
    fn create_cipher(&self, key: [u8; 16], _encrypt: bool) -> Box<dyn Aes128CmSha1_80Cipher> {
        Box::new(Counter(key))
    }
}

impl SupportedAeadAes128Gcm for Srtp {
    fn create_cipher(&self, key: [u8; 16], _encrypt: bool) -> Box<dyn AeadAes128GcmCipher> {
        Box::new(Gcm(aes_gcm::Aes128Gcm::new(&Array(key))))
    }
}

impl SupportedAeadAes256Gcm for Srtp {
    fn create_cipher(&self, key: [u8; 32], _encrypt: bool) -> Box<dyn AeadAes256GcmCipher> {
        Box::new(Gcm(aes_gcm::Aes256Gcm::new(&Array(key))))
    }
}

struct Counter([u8; 16]);

impl fmt::Debug for Counter {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Counter")
    }
}

impl Aes128CmSha1_80Cipher for Counter {
    fn encrypt(
        &mut self,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        let output = output.get_mut(..input.len()).ok_or_else(too_short)?;
        output.copy_from_slice(input);
        ctr::Ctr128BE::<aes::Aes128>::new(&Array(self.0), &Array(*iv)).apply_keystream(output);
        Ok(())
    }

    fn decrypt(
        &mut self,
        iv: &[u8; 16],
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), CryptoError> {
        self.encrypt(iv, input, output)
    }
}

struct Gcm<C>(C);

impl<C> fmt::Debug for Gcm<C> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Gcm")
    }
}

const TAG: usize = 16;

macro_rules! gcm {
    ($cipher:ty, $role:ident, $profile:ident) => {
        impl $role for Gcm<$cipher> {
            fn encrypt(
                &mut self,
                iv: &[u8; $profile::IV_LEN],
                aad: &[u8],
                input: &[u8],
                output: &mut [u8],
            ) -> Result<(), CryptoError> {
                let output = output.get_mut(..input.len() + TAG).ok_or_else(too_short)?;
                let (text, tag) = output.split_at_mut(input.len());
                text.copy_from_slice(input);
                let made = self
                    .0
                    .encrypt_inout_detached(&Nonce::from(*iv), aad, text.into())
                    .map_err(|_| CryptoError::Other("too long to encrypt".to_owned()))?;
                tag.copy_from_slice(&made);
                Ok(())
            }

            fn decrypt(
                &mut self,
                iv: &[u8; $profile::IV_LEN],
                aads: &[&[u8]],
                input: &[u8],
                output: &mut [u8],
            ) -> Result<usize, CryptoError> {
                let (text, tag) = input.split_last_chunk::<TAG>().ok_or_else(too_short)?;
                let output = output.get_mut(..text.len()).ok_or_else(too_short)?;
                output.copy_from_slice(text);
                let joined;
                let aad = match aads {
                    [one] => *one,
                    _ => {
                        joined = aads.concat();
                        &joined
                    }
                };
                self.0
                    .decrypt_inout_detached(&Nonce::from(*iv), aad, output.into(), &Tag::from(*tag))
                    .map_err(|_| CryptoError::Other("a packet was changed".to_owned()))?;
                Ok(text.len())
            }
        }
    };
}

gcm!(aes_gcm::Aes128Gcm, AeadAes128GcmCipher, AeadAes128Gcm);
gcm!(aes_gcm::Aes256Gcm, AeadAes256GcmCipher, AeadAes256Gcm);

fn too_short() -> CryptoError {
    CryptoError::Other("too little room".to_owned())
}

#[derive(Debug)]
struct Dtls;

impl DtlsProvider for Dtls {
    /// The caller always brings one, see `certificate.rs`.
    fn generate_certificate(&self) -> Option<DtlsCert> {
        None
    }

    fn new_dtls(
        &self,
        certificate: &DtlsCert,
        now: Instant,
        version: DtlsVersion,
        mtu: Option<usize>,
    ) -> Result<Box<dyn DtlsInstance>, CryptoError> {
        // ICE has already shown that the other side is where it says, which the cookie is for.
        let mut config = dimpl::Config::builder().use_server_cookie(false);
        if let Some(mtu) = mtu {
            config = config.mtu(mtu);
        }
        let config = Arc::new(
            config
                .build()
                .map_err(|error| CryptoError::Other(error.to_string()))?,
        );
        let certificate = certificate.clone();
        let dtls = match version {
            DtlsVersion::Dtls13 => dimpl::Dtls::new_13(config, certificate, now),
            DtlsVersion::Auto => dimpl::Dtls::new_auto(config, certificate, now),
            _ => dimpl::Dtls::new_12(config, certificate, now),
        };
        Ok(Box::new(Connection(dtls)))
    }
}

struct Connection(dimpl::Dtls);

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Connection")
    }
}

impl DtlsInstance for Connection {
    fn set_active(&mut self, active: bool) {
        self.0.set_active(active);
    }

    fn handle_packet(&mut self, packet: &[u8]) -> Result<(), DtlsImplError> {
        self.0.handle_packet(packet)
    }

    fn poll_output<'a>(&mut self, buffer: &'a mut [u8]) -> DtlsOutput<'a> {
        self.0.poll_output(buffer)
    }

    fn handle_timeout(&mut self, now: Instant) -> Result<(), DtlsImplError> {
        self.0.handle_timeout(now)
    }

    fn send_application_data(&mut self, data: &[u8]) -> Result<usize, DtlsImplError> {
        self.0.send_application_data(data)
    }

    fn is_active(&self) -> bool {
        self.0.is_active()
    }

    fn protocol_version(&self) -> Option<ProtocolVersion> {
        self.0.protocol_version()
    }

    fn is_closing(&self) -> bool {
        self.0.is_closing()
    }

    fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    fn close(&mut self) -> Result<(), DtlsImplError> {
        self.0.close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test case 4 of the GCM specification, and what comes from changing it.
    #[test]
    fn gcm_gives_known_answers() {
        fn hex(text: &str) -> Vec<u8> {
            let digits = text.as_bytes().chunks(2);
            digits
                .map(|two| u8::from_str_radix(str::from_utf8(two).unwrap(), 16).unwrap())
                .collect()
        }
        let key = hex("feffe9928665731c6d6a8f9467308308").try_into().unwrap();
        let iv = hex("cafebabefacedbaddecaf888").try_into().unwrap();
        let aad = hex("feedfacedeadbeeffeedfacedeadbeefabaddad2");
        let text = hex(
            "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c9595680953\
             2fcf0e2449a6b525b16aedf5aa0de657ba637b39",
        );
        let mut cipher = SupportedAeadAes128Gcm::create_cipher(&Srtp, key, true);
        let mut sealed = vec![0; text.len() + TAG];
        cipher.encrypt(&iv, &aad, &text, &mut sealed).unwrap();
        assert_eq!(
            sealed[text.len()..],
            hex("5bc94fbc3221a5db94fae95ae7121a47")
        );
        let mut opened = vec![0; text.len()];
        let parts = [&aad[..7], &aad[7..]];
        assert_eq!(
            cipher.decrypt(&iv, &parts, &sealed, &mut opened).unwrap(),
            text.len()
        );
        assert_eq!(opened, text);
        sealed[3] ^= 1;
        assert!(cipher.decrypt(&iv, &parts, &sealed, &mut opened).is_err());
        assert!(
            cipher
                .decrypt(&iv, &parts, &sealed[..9], &mut opened)
                .is_err()
        );
    }

    /// RFC 5769 and RFC 8489 use this password and realm.
    #[test]
    fn turn_keys_are_the_known_ones() {
        assert_eq!(
            turn_key("user", "realm", "pass"),
            [
                0x84, 0x93, 0xfb, 0xc5, 0x3b, 0xa5, 0x82, 0xfb, 0x4c, 0x04, 0x4c, 0x45, 0x6b, 0xdc,
                0x40, 0xeb
            ]
        );
    }
}
