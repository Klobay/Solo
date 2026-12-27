//! Downloads, checked against a known checksum.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::Once;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};

pub use ureq::Error;

const LARGEST: u64 = 300 * 1024 * 1024;

pub fn agent() -> ureq::Agent {
    static PROVIDER: Once = Once::new();
    PROVIDER.call_once(|| {
        // Deprecated for lacking post-quantum keys, but it builds everywhere without extra tools.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    let tls = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .user_agent("solo-app")
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(15)))
        .build()
        .new_agent()
}

pub fn sha256(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// Saves `url` as `path`. Nothing stays on disk unless its SHA-256 is `expected`.
/// `progress` gets the share that is done, 0 to 1.
pub fn download(url: &str, expected: &str, path: &Path, mut progress: impl FnMut(f32)) -> Result<()> {
    let mut answer = agent().get(url).call().context("The download did not start")?;
    let size = answer.body().content_length().unwrap_or(0);
    ensure!(size <= LARGEST, "The download is too large");
    let save = || -> Result<String> {
        let mut file = std::fs::File::create(path)?;
        let mut body = answer.body_mut().with_config().limit(LARGEST).reader();
        let (mut hash, mut done, mut buf) = (Sha256::new(), 0u64, vec![0; 64 * 1024]);
        loop {
            let n = body.read(&mut buf).context("The download stopped")?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            hash.update(&buf[..n]);
            done += n as u64;
            progress(done as f32 / size.max(done) as f32);
        }
        Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
    };
    let result = { save }();
    if !matches!(&result, Ok(hash) if hash == expected) {
        let _ = std::fs::remove_file(path);
        result?;
        bail!("The download is not the expected file");
    }
    Ok(())
}
