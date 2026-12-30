//! TLS for FTPS (§16.6): the system's trusted roots, a CA file, or one pinned certificate.
//! Verification is never switched off.

use std::path::Path;
use std::sync::{Arc, Mutex};

use daemun_core::remote::TlsMin;
use tokio_rustls::rustls::client::WebPkiServerVerifier;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::crypto::{self, WebPkiSupportedAlgorithms};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{
    self, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};

/// SHA-256 of a certificate, as `AB:CD:...`.
pub fn cert_fingerprint(der: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, der)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// The last certificate a connection refused: `share test` shows it, and `pin_renew` pins it
/// (§16.6).
#[derive(Debug, Clone, Default)]
pub struct Refused(Arc<Mutex<Noted>>);

#[derive(Debug, Default)]
struct Noted {
    fingerprint: Option<String>,
    /// Refused since the last `take`.
    fresh: bool,
    count: u64,
}

impl Refused {
    /// Its SHA-256, as `AB:CD:...`.
    pub fn fingerprint(&self) -> Option<String> {
        let noted = self.0.lock().expect("refused lock");
        noted.fingerprint.clone()
    }

    /// How many times a certificate was refused.
    pub fn count(&self) -> u64 {
        self.0.lock().expect("refused lock").count
    }

    /// The same as `fingerprint`, once for each refusal.
    pub fn take(&self) -> Option<String> {
        let mut noted = self.0.lock().expect("refused lock");
        std::mem::take(&mut noted.fresh)
            .then(|| noted.fingerprint.clone())
            .flatten()
    }
}

/// The TLS settings of a share, and where a refused certificate is noted.
pub fn client_config(
    min: TlsMin,
    ca: Option<&Path>,
    pin: Option<[u8; 32]>,
) -> anyhow::Result<(Arc<ClientConfig>, Refused)> {
    // ring, as in the web console (no CMake/NASM on Windows); rustls marks it deprecated
    // for lacking post-quantum key exchange.
    #[allow(deprecated)]
    let provider = Arc::new(crypto::ring::default_provider());
    let versions: &[&'static rustls::SupportedProtocolVersion] = match min {
        TlsMin::V12 => &[&rustls::version::TLS13, &rustls::version::TLS12],
        TlsMin::V13 => &[&rustls::version::TLS13],
    };
    let builder =
        ClientConfig::builder_with_provider(provider.clone()).with_protocol_versions(versions)?;
    let inner: Arc<dyn ServerCertVerifier> = if let Some(pin) = pin {
        Arc::new(Pinned {
            pin,
            algs: provider.signature_verification_algorithms,
        })
    } else {
        let mut roots = RootCertStore::empty();
        match ca {
            Some(path) => {
                for cert in CertificateDer::pem_file_iter(path)
                    .map_err(|e| anyhow::anyhow!("reading CA file {}: {e}", path.display()))?
                {
                    roots.add(
                        cert.map_err(|e| anyhow::anyhow!("CA file {}: {e}", path.display()))?,
                    )?;
                }
            }
            None => {
                let found = rustls_native_certs::load_native_certs();
                roots.add_parsable_certificates(found.certs);
            }
        }
        if roots.is_empty() {
            anyhow::bail!("no trusted root certificates found");
        }
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider).build()?
    };
    let refused = Refused::default();
    let config = builder
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Noting {
            inner,
            refused: refused.clone(),
        }))
        .with_no_client_auth();
    Ok((Arc::new(config), refused))
}

/// Decides exactly as `inner` does, and notes the certificate when `inner` refuses it.
#[derive(Debug)]
struct Noting {
    inner: Arc<dyn ServerCertVerifier>,
    refused: Refused,
}

impl ServerCertVerifier for Noting {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
            .inspect_err(|_| {
                let mut noted = self.refused.0.lock().expect("refused lock");
                noted.fingerprint = Some(cert_fingerprint(end_entity.as_ref()));
                noted.fresh = true;
                noted.count += 1;
            })
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// Accepts exactly one certificate, by its SHA-256, whatever its name or issuer. The
/// handshake signature is still checked, so the server must hold that certificate's key.
#[derive(Debug)]
struct Pinned {
    pin: [u8; 32],
    algs: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let got = ring::digest::digest(&ring::digest::SHA256, end_entity.as_ref());
        if got.as_ref() == self.pin {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(format!(
                "the server's certificate {} is not the pinned one",
                cert_fingerprint(end_entity.as_ref())
            )))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}
