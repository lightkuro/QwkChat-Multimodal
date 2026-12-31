//! The certificate for https on the home network. No authority signs for a private address, so the app makes its own,
//! once per address: a browser asks about it the first time and then remembers it. The key stays on this PC, wrapped
//! by Windows for this account.

use std::net::IpAddr;
use std::sync::Arc;

use base64::Engine;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};

use crate::{settings, vault};

fn b64(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}

fn unb64(v: &Value) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(v.as_str()?).ok()
}

/// (certificate, key) from the file, if they're for this address.
fn kept(ip: IpAddr) -> Option<(Vec<u8>, Vec<u8>)> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(settings::app_dir().join("lan-cert.json")).ok()?).ok()?;
    (v["ip"].as_str()? == ip.to_string()).then_some(())?;
    Some((unb64(&v["cert"])?, vault::dpapi(&unb64(&v["key"])?, false).ok()?.as_bytes().to_vec()))
}

fn make(ip: IpAddr, name: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
    let bad = |e: rcgen::Error| format!("The certificate couldn't be made ({e}).");
    let mut names = vec![ip.to_string()];
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        names.extend([name.to_string(), format!("{name}.local")]);
    }
    let key = rcgen::KeyPair::generate().map_err(bad)?;
    let mut p = rcgen::CertificateParams::new(names).map_err(bad)?;
    p.distinguished_name.push(rcgen::DnType::CommonName, "QwkChat on this PC");
    let cert = p.self_signed(&key).map_err(bad)?;
    Ok((cert.der().to_vec(), key.serialize_der()))
}

/// What a TLS server needs, and the certificate's SHA-256 fingerprint to compare in the browser.
pub fn server(ip: IpAddr, name: &str) -> Result<(Arc<rustls::ServerConfig>, String), String> {
    let (cert, key) = match kept(ip) {
        Some(x) => x,
        None => {
            let (cert, key) = make(ip, name)?;
            let wrapped = vault::dpapi(&key, true).map_err(|e| format!("The system wouldn't keep the certificate's key ({e})."))?;
            let v = json!({ "ip": ip.to_string(), "cert": b64(&cert), "key": b64(wrapped.as_bytes()) });
            let _ = std::fs::create_dir_all(settings::app_dir());
            std::fs::write(settings::app_dir().join("lan-cert.json"), v.to_string()).map_err(|e| format!("The certificate couldn't be saved ({e})."))?;
            (cert, key)
        }
    };
    config(cert, key)
}

fn config(cert: Vec<u8>, key: Vec<u8>) -> Result<(Arc<rustls::ServerConfig>, String), String> {
    // (the other provider needs a C toolchain to build; this one is only without the newest key exchanges)
    #[allow(deprecated)]
    let ring = rustls::crypto::ring::default_provider();
    let print = ring.cipher_suites.iter().find_map(|s| match s {
        rustls::SupportedCipherSuite::Tls13(s) if s.common.hash_provider.output_len() == 32 => Some(s.common.hash_provider.hash(&cert)),
        _ => None,
    });
    let print = print.map(|h| h.as_ref().iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")).unwrap_or_default();
    let bad = |e: rustls::Error| format!("The certificate couldn't be used ({e}).");
    let c = rustls::ServerConfig::builder_with_provider(Arc::new(ring))
        .with_safe_default_protocol_versions()
        .map_err(bad)?
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert)], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)))
        .map_err(bad)?;
    Ok((Arc::new(c), print))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_certificate_works() {
        let (cert, key) = make("192.168.1.20".parse().unwrap(), "my-pc").unwrap();
        let (_, print) = config(cert, key).unwrap();
        assert_eq!((print.len(), print.matches(':').count()), (95, 31));
        assert!(config(vec![1, 2, 3], vec![4]).is_err());
    }
}
