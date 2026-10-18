// network_ca.rs
//
// HTTP client helper for closed / standalone networks whose services are signed
// by an internal Certificate Authority.
//
// On Windows, reqwest uses the native TLS stack (SChannel), so a CA that is
// installed in "Trusted Root Certification Authorities" is trusted automatically
// and nothing else is needed.
//
// As a fallback (CA not installed in the OS store), point one of these
// environment variables at a PEM/CRT file and it will be added as an extra
// trusted root for requests made with `http_client_builder()`:
//   MEETILY_CA_BUNDLE, REQUESTS_CA_BUNDLE, SSL_CERT_FILE

use log::{info, warn};

const CA_ENV_VARS: [&str; 3] = ["MEETILY_CA_BUNDLE", "REQUESTS_CA_BUNDLE", "SSL_CERT_FILE"];

/// Returns a `reqwest::ClientBuilder` that also trusts the optional custom CA bundle.
pub fn http_client_builder() -> reqwest::ClientBuilder {
    let mut builder = reqwest::Client::builder();

    for var in CA_ENV_VARS {
        let Ok(path) = std::env::var(var) else { continue };
        let path = path.trim().trim_matches('"').to_string();
        if path.is_empty() {
            continue;
        }

        match std::fs::read(&path) {
            Ok(bytes) => {
                let mut added = 0usize;
                // A bundle may contain several PEM certificates; add each one.
                for pem in split_pem_certificates(&bytes) {
                    match reqwest::Certificate::from_pem(pem.as_bytes()) {
                        Ok(cert) => {
                            builder = builder.add_root_certificate(cert);
                            added += 1;
                        }
                        Err(e) => warn!("Skipping invalid certificate in {} ({}): {}", path, var, e),
                    }
                }
                // DER-encoded single certificate (.cer/.crt exported in binary form)
                if added == 0 {
                    match reqwest::Certificate::from_der(&bytes) {
                        Ok(cert) => {
                            builder = builder.add_root_certificate(cert);
                            added = 1;
                        }
                        Err(e) => warn!("Could not parse CA file {} ({}): {}", path, var, e),
                    }
                }
                info!("Loaded {} custom CA certificate(s) from {} ({})", added, path, var);
            }
            Err(e) => warn!("Could not read CA file {} ({}): {}", path, var, e),
        }
        break; // first configured variable wins
    }

    builder
}

/// Build a client with the optional custom CA and the given timeout.
pub fn http_client(timeout: std::time::Duration) -> reqwest::Client {
    http_client_builder()
        .timeout(timeout)
        .build()
        .unwrap_or_else(|e| {
            warn!("Failed to build HTTP client with custom CA ({}), using default client", e);
            reqwest::Client::new()
        })
}

fn split_pem_certificates(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut certs = Vec::new();
    let mut current = String::new();
    let mut inside = false;
    for line in text.lines() {
        if line.contains("-----BEGIN CERTIFICATE-----") {
            inside = true;
            current.clear();
        }
        if inside {
            current.push_str(line.trim());
            current.push('\n');
        }
        if line.contains("-----END CERTIFICATE-----") && inside {
            inside = false;
            certs.push(current.clone());
        }
    }
    certs
}
