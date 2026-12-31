//! The Installation key (ADR 0034), which encrypts what Warder must keep but not reveal. It is only in the server's
//! environment and in memory, so that a stolen Backup gives away nothing that it encrypts.

use std::str::FromStr;

use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, NONCE_LEN, Nonce, RandomizedNonceKey},
    hkdf::{HKDF_SHA256, KeyType, Prk, Salt},
};

/// How many characters it needs, so that nobody who has what it encrypts can guess it.
const SHORTEST: usize = 32;

/// What the encrypting key is derived for. Another use gets another name, and so another key. It never changes, or
/// what was sealed before could not be opened.
const SECRETS_IN_SETTINGS: &[u8] = b"warder: secrets in the settings";
/// What the mark is derived for by which a sealed secret says which key made it.
const MARK_OF_THE_KEY: &[u8] = b"warder: mark of the installation key";

/// The first byte of what is sealed, so that another way to do it can follow.
const VERSION: u8 = 1;
const MARK_LENGTH: usize = 8;
/// The version, the mark and the nonce, which stand before what is encrypted.
const HEADER: usize = 1 + MARK_LENGTH + NONCE_LEN;

/// The secret in `SECRET_KEY_BASE`. It cannot be printed.
#[derive(Clone)]
pub struct InstallationKey(Prk);

/// Why an [`InstallationKey`] is refused. It does not repeat it.
#[derive(Debug, thiserror::Error)]
#[error("SECRET_KEY_BASE needs at least {SHORTEST} characters, so that nobody can guess it")]
pub struct InvalidInstallationKey;

/// Why a sealed secret was not opened.
#[derive(Debug, PartialEq, thiserror::Error)]
pub enum Unopened {
    /// Putting the right one back opens it.
    #[error("it was encrypted with another Installation key")]
    AnotherKey,
    /// It was changed, or sealed for another setting.
    #[error("it is damaged, or belongs to another setting")]
    Damaged,
}

impl FromStr for InstallationKey {
    type Err = InvalidInstallationKey;

    fn from_str(text: &str) -> Result<Self, InvalidInstallationKey> {
        let text = text.trim();
        if text.chars().count() < SHORTEST {
            return Err(InvalidInstallationKey);
        }
        let salt = Salt::new(HKDF_SHA256, b"warder");
        Ok(Self(salt.extract(text.as_bytes())))
    }
}

impl InstallationKey {
    /// Encrypts `secret`, which only [`Self::open`] with this key and the same `setting` gives back. `setting` is a name
    /// that never changes and that no other secret has.
    pub fn seal(&self, setting: &str, secret: &str) -> Vec<u8> {
        let mut encrypted = secret.as_bytes().to_vec();
        let nonce = self
            .encrypting()
            .seal_in_place_append_tag(Aad::from(setting), &mut encrypted)
            .expect("a secret of a setting is short enough to encrypt");
        let mut sealed = vec![VERSION];
        sealed.extend(self.mark());
        sealed.extend(nonce.as_ref());
        sealed.extend(encrypted);
        sealed
    }

    /// Opens what [`Self::seal`] made for `setting`.
    pub fn open(&self, setting: &str, sealed: &[u8]) -> Result<String, Unopened> {
        let (header, encrypted) = sealed.split_at_checked(HEADER).ok_or(Unopened::Damaged)?;
        let (mark, nonce) = header[1..].split_at(MARK_LENGTH);
        if header[0] != VERSION {
            return Err(Unopened::Damaged);
        }
        if mark != self.mark() {
            return Err(Unopened::AnotherKey);
        }
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| Unopened::Damaged)?;
        let mut encrypted = encrypted.to_vec();
        let secret = self
            .encrypting()
            .open_in_place(nonce, Aad::from(setting), &mut encrypted)
            .map_err(|_| Unopened::Damaged)?;
        String::from_utf8(secret.to_vec()).map_err(|_| Unopened::Damaged)
    }

    fn encrypting(&self) -> RandomizedNonceKey {
        let key: [u8; 32] = self.derived_for(SECRETS_IN_SETTINGS);
        RandomizedNonceKey::new(&AES_256_GCM, &key).expect("the key has the length it needs")
    }

    /// Tells this key from others, and gives nothing of it away.
    fn mark(&self) -> [u8; MARK_LENGTH] {
        self.derived_for(MARK_OF_THE_KEY)
    }

    fn derived_for<const LENGTH: usize>(&self, purpose: &[u8]) -> [u8; LENGTH] {
        let mut derived = [0; LENGTH];
        self.0
            .expand(&[purpose], Bytes(LENGTH))
            .and_then(|key| key.fill(&mut derived))
            .expect("HKDF gives this many bytes");
        derived
    }
}

/// How many bytes to derive.
struct Bytes(usize);

impl KeyType for Bytes {
    fn len(&self) -> usize {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(letter: &str) -> InstallationKey {
        letter.repeat(SHORTEST).parse().unwrap()
    }

    #[test]
    fn a_secret_opens_only_with_the_key_that_sealed_it_and_for_its_own_setting() {
        let sealed = key("a").seal("smtp password", "correct horse");
        assert!(!sealed.windows(7).any(|it| it == b"correct"));
        // The same key after a restart.
        let opened = key("a").open("smtp password", &sealed);
        assert_eq!(opened.as_deref(), Ok("correct horse"));

        let with_another = key("b").open("smtp password", &sealed);
        assert_eq!(with_another, Err(Unopened::AnotherKey));
        let for_another = key("a").open("another setting", &sealed);
        assert_eq!(for_another, Err(Unopened::Damaged));

        // Another key's mark in front does not make it open.
        let mut marked = key("b").seal("smtp password", "");
        marked.truncate(1 + MARK_LENGTH);
        marked.extend(&sealed[1 + MARK_LENGTH..]);
        let marked = key("b").open("smtp password", &marked);
        assert_eq!(marked, Err(Unopened::Damaged));

        // Nor does it open once anything of it was changed or cut off.
        for at in 0..sealed.len() {
            let mut changed = sealed.clone();
            changed[at] ^= 1;
            assert!(key("a").open("smtp password", &changed).is_err(), "{at}");
            assert!(key("a").open("smtp password", &sealed[..at]).is_err());
        }
    }
}
