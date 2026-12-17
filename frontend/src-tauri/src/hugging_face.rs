use anyhow::{bail, Result};
use reqwest::Url;

pub(crate) fn download_url(source: &str) -> Result<String> {
    with_endpoint(source, std::env::var("HF_ENDPOINT").ok().as_deref())
}

fn with_endpoint(source: &str, endpoint: Option<&str>) -> Result<String> {
    let Some(path) = source.strip_prefix("https://huggingface.co/") else {
        return Ok(source.to_owned());
    };
    let Some(base) = endpoint.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(source.to_owned());
    };

    let url = Url::parse(base).map_err(|_| anyhow::anyhow!("Invalid HF_ENDPOINT URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("HF_ENDPOINT must be an HTTP(S) base URL without credentials, query or fragment");
    }

    // Keep mirror path prefixes and the catalog's exact revision and filename.
    Ok(format!("{}/{}", url.as_str().trim_end_matches('/'), path))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: &str = "https://huggingface.co/org/model/resolve/abc123/file.bin";

    #[test]
    fn keeps_default_and_unrelated_urls() {
        for endpoint in [None, Some("  ")] {
            assert_eq!(with_endpoint(MODEL, endpoint).unwrap(), MODEL);
        }
        let other = "https://huggingface.co.example.org/model";
        assert_eq!(
            with_endpoint(other, Some("https://mirror.test")).unwrap(),
            other
        );
    }

    #[test]
    fn preserves_mirror_prefix_and_revision() {
        for base in ["http://localhost:8000/hub", " http://localhost:8000/hub/ "] {
            assert_eq!(
                with_endpoint(MODEL, Some(base)).unwrap(),
                "http://localhost:8000/hub/org/model/resolve/abc123/file.bin"
            );
        }
    }

    #[test]
    fn rejects_invalid_bases_without_echoing_them() {
        for base in [
            "invalid",
            "file:///tmp",
            "https://user:password@mirror.test",
            "https://mirror.test/?token=secret",
            "https://mirror.test/#fragment",
        ] {
            let error = with_endpoint(MODEL, Some(base)).unwrap_err();
            assert!(!error.to_string().contains(base));
        }
    }
}
