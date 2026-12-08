//! A certificate with its private key, as it is stored and as it is served.

use std::sync::{Arc, PoisonError, RwLock};

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction};
use tokio_rustls::rustls::{
    self,
    crypto::aws_lc_rs,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer, pem::PemObject},
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use x509_parser::parse_x509_certificate;

use super::AcmeDirectory;
use crate::storage;

#[derive(Clone)]
pub struct Certificate {
    key: Arc<CertifiedKey>,
    pub not_before: Timestamp,
    pub not_after: Timestamp,
}

#[derive(Debug, thiserror::Error)]
pub enum Unusable {
    #[error("the certificate cannot be read")]
    Unreadable,
    #[error("the certificate cannot be served: {0}")]
    Tls(#[from] rustls::Error),
}

impl Certificate {
    pub fn new(chain: &str, private_key: &[u8]) -> Result<Self, Unusable> {
        let chain: Vec<_> = CertificateDer::pem_slice_iter(chain.as_bytes())
            .collect::<Result<_, _>>()
            .map_err(|_| Unusable::Unreadable)?;
        let own = chain.first().ok_or(Unusable::Unreadable)?;
        let (_, parsed) = parse_x509_certificate(own).map_err(|_| Unusable::Unreadable)?;
        let time = |time: x509_parser::time::ASN1Time| {
            Timestamp::from_second(time.timestamp()).map_err(|_| Unusable::Unreadable)
        };
        let validity = parsed.validity();
        let (not_before, not_after) = (time(validity.not_before)?, time(validity.not_after)?);
        let private_key = PrivatePkcs8KeyDer::from(private_key.to_vec());
        // This also checks that the key is the certificate's.
        let provider = aws_lc_rs::default_provider();
        let key = CertifiedKey::from_der(chain, private_key.into(), &provider)?;
        Ok(Self {
            key: Arc::new(key),
            not_before,
            not_after,
        })
    }

    /// The host's own, without those that vouch for it.
    pub fn own(&self) -> &CertificateDer<'static> {
        &self.key.cert[0]
    }
}

/// The certificate that new connections get. Cloning it gives the same one.
#[derive(Clone, Debug, Default)]
pub struct Serving(Arc<RwLock<Option<Arc<CertifiedKey>>>>);

impl Serving {
    pub fn set(&self, certificate: &Certificate) {
        let mut serving = self.0.write().unwrap_or_else(PoisonError::into_inner);
        *serving = Some(certificate.key.clone());
    }
}

impl ResolvesServerCert for Serving {
    /// Without a certificate, the connection is refused.
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let serving = self.0.read().unwrap_or_else(PoisonError::into_inner);
        serving.clone()
    }
}

/// What the database has of a certificate.
pub struct Stored {
    pub chain: String,
    pub private_key: Vec<u8>,
}

impl Stored {
    pub fn load(
        transaction: &Transaction<'_>,
        directory: &AcmeDirectory,
        host: &str,
    ) -> Result<Option<Self>, storage::Error> {
        let sql = "SELECT chain, private_key FROM certificates WHERE directory = ?1 AND host = ?2";
        let stored = transaction.query_row(sql, (&directory.0, host), |row| {
            Ok(Self {
                chain: row.get(0)?,
                private_key: row.get(1)?,
            })
        });
        Ok(stored.optional()?)
    }

    pub fn save(
        &self,
        transaction: &Transaction<'_>,
        directory: &AcmeDirectory,
        host: &str,
        now: Timestamp,
    ) -> Result<(), storage::Error> {
        transaction.execute(
            "INSERT OR REPLACE INTO certificates (directory, host, private_key, chain, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5)",
            (
                &directory.0,
                host,
                &self.private_key,
                &self.chain,
                now.as_millisecond(),
            ),
        )?;
        Ok(())
    }
}
