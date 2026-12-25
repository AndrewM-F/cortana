use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::{Client, Url};
use serde::Deserialize;

use super::{
    MAX_CATALOG_BYTES, SignedModelCatalog, VerifiedModelCatalog, verify_signed_model_catalog,
};
use crate::addon::{TrustedAddonKey, release_trusted_keys};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseConfig {
    release_feed: ReleaseFeed,
}

#[derive(Deserialize)]
struct ReleaseFeed {
    base: String,
    app: String,
}

fn release_catalog_url() -> Result<Url> {
    let config: ReleaseConfig = serde_json::from_str(include_str!(
        "../../../../apps/desktop-electrobun/release-config.json"
    ))
    .map_err(|_| anyhow::anyhow!("model_catalog_release_feed_invalid"))?;
    let mut url = Url::parse(&config.release_feed.base)
        .map_err(|_| anyhow::anyhow!("model_catalog_release_feed_invalid"))?;
    anyhow::ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "model_catalog_release_feed_invalid"
    );
    url.path_segments_mut()
        .map_err(|_| anyhow::anyhow!("model_catalog_release_feed_invalid"))?
        .pop_if_empty()
        .push(&config.release_feed.app)
        .push(&format!("v{}", env!("CARGO_PKG_VERSION")))
        .push("model-catalog-v1.json");
    Ok(url)
}

fn release_client() -> Result<Client> {
    Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .context("model_catalog_release_unavailable")
}

pub async fn fetch_release_model_catalog() -> Result<VerifiedModelCatalog> {
    fetch_catalog(
        &release_client()?,
        release_catalog_url()?,
        &release_trusted_keys(),
    )
    .await
}

async fn fetch_catalog(
    client: &Client,
    url: Url,
    keys: &[TrustedAddonKey],
) -> Result<VerifiedModelCatalog> {
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("model_catalog_release_unavailable"))?;
    anyhow::ensure!(
        response.status() == reqwest::StatusCode::OK,
        "model_catalog_release_unavailable"
    );
    anyhow::ensure!(
        response
            .content_length()
            .is_none_or(|length| length <= MAX_CATALOG_BYTES),
        "model_catalog_release_too_large"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow::anyhow!("model_catalog_release_unavailable"))?
    {
        anyhow::ensure!(
            (bytes.len() as u64).saturating_add(chunk.len() as u64) <= MAX_CATALOG_BYTES,
            "model_catalog_release_too_large"
        );
        bytes.extend_from_slice(&chunk);
    }
    let keys = keys.to_vec();
    tokio::task::spawn_blocking(move || {
        let signed: SignedModelCatalog = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("model_catalog_release_invalid"))?;
        verify_signed_model_catalog(&signed, &keys)
            .map_err(|_| anyhow::anyhow!("model_catalog_release_invalid"))
    })
    .await
    .map_err(|_| anyhow::anyhow!("model_catalog_release_unavailable"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addon::AddonSigningKeyConfig;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        task::JoinHandle,
    };

    struct Fixture {
        url: Url,
        task: JoinHandle<()>,
        directory: tempfile::TempDir,
    }

    impl Fixture {
        async fn start(body: Vec<u8>, status: &str) -> Self {
            let mut response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes();
            response.extend(body);
            Self::raw(response).await
        }

        async fn raw(response: Vec<u8>) -> Self {
            Self::raw_with_stall(response, false).await
        }

        async fn raw_with_stall(response: Vec<u8>, stall: bool) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let ledger = directory.path().join("server.json");
            let mut record = serde_json::json!({
                "owner": "model catalog release test", "pid": std::process::id(),
                "state": "planned", "address": null,
            });
            std::fs::write(&ledger, serde_json::to_vec(&record).unwrap()).unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            record["state"] = "running".into();
            record["address"] = address.to_string().into();
            std::fs::write(&ledger, serde_json::to_vec(&record).unwrap()).unwrap();
            let task = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0_u8; 4096];
                let _ = stream.read(&mut request).await;
                let _ = stream.write_all(&response).await;
                if stall {
                    std::future::pending::<()>().await;
                }
            });
            Self {
                url: format!("http://{address}/catalog.json").parse().unwrap(),
                task,
                directory,
            }
        }

        async fn stop(self) {
            self.task.abort();
            if let Err(error) = self.task.await {
                assert!(error.is_cancelled(), "fixture failed: {error}");
            }
            let ledger = self.directory.path().join("server.json");
            let mut record: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&ledger).unwrap()).unwrap();
            record["state"] = "stopped_task_joined".into();
            std::fs::write(ledger, serde_json::to_vec(&record).unwrap()).unwrap();
        }
    }

    fn fixture_keys() -> Vec<TrustedAddonKey> {
        let key: AddonSigningKeyConfig = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/model-catalog-v1.rust-public-key.synthetic.json"
        ))
        .unwrap();
        vec![key.trusted_key().unwrap()]
    }

    fn fixture_body() -> Vec<u8> {
        include_bytes!("../../../../tests/fixtures/model-catalog-v1.rust-signed.synthetic.json")
            .to_vec()
    }

    fn fixture_client() -> Client {
        Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn the_release_catalog_is_fetched_through_the_configured_proxy() {
        const MARK: &str = "CORTANA_TEST_CATALOG_PROXY";
        if std::env::var_os(MARK).is_some() {
            assert!(fetch_release_model_catalog().await.is_err());
            return;
        }
        // The proxy variables are process-wide: check them in a child.
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", proxy.local_addr().unwrap());
        let child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "model_catalog::release::tests::the_release_catalog_is_fetched_through_the_configured_proxy",
            ])
            .env(MARK, "1")
            .env("HTTPS_PROXY", &address)
            .env("https_proxy", &address)
            .env("NO_PROXY", "")
            .env("no_proxy", "")
            .stdout(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(10), proxy.accept())
            .await
            .expect("the proxy is asked")
            .unwrap();
        let mut head = [0_u8; 1024];
        let read = stream.read(&mut head).await.unwrap();
        drop(stream);
        assert!(head[..read].starts_with(b"CONNECT "));
        assert!(child.wait_with_output().await.unwrap().status.success());
    }

    #[tokio::test]
    async fn release_fetch_verifies_the_signed_catalog_before_returning_metadata() {
        let server = Fixture::start(fixture_body(), "200 OK").await;
        let client = fixture_client();
        let result = fetch_catalog(&client, server.url.clone(), &fixture_keys()).await;
        server.stop().await;
        let catalog = result.expect("valid signed release catalog");
        assert!(!catalog.catalog().models.is_empty());
    }

    #[tokio::test]
    async fn release_fetch_rejects_tampering_and_untrusted_signing_keys() {
        let mut signed: SignedModelCatalog = serde_json::from_slice(&fixture_body()).unwrap();
        signed.catalog.models[0].max_tokens += 1;
        for (body, keys) in [
            (serde_json::to_vec(&signed).unwrap(), fixture_keys()),
            (fixture_body(), vec![]),
        ] {
            let server = Fixture::start(body, "200 OK").await;
            let result = fetch_catalog(&fixture_client(), server.url.clone(), &keys).await;
            server.stop().await;
            assert_eq!(
                result.unwrap_err().to_string(),
                "model_catalog_release_invalid"
            );
        }
    }

    #[tokio::test]
    async fn release_fetch_rejects_an_oversized_advertised_body_before_reading_it() {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            MAX_CATALOG_BYTES + 1
        )
        .into_bytes();
        let server = Fixture::raw(response).await;
        let result = fetch_catalog(&fixture_client(), server.url.clone(), &fixture_keys()).await;
        server.stop().await;
        assert_eq!(
            result.unwrap_err().to_string(),
            "model_catalog_release_too_large"
        );
    }

    #[tokio::test]
    async fn release_fetch_does_not_follow_redirects_even_to_a_valid_catalog() {
        let target = Fixture::start(fixture_body(), "200 OK").await;
        let response = format!(
            "HTTP/1.1 302 Found\r\nLocation: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            target.url
        )
        .into_bytes();
        let redirect = Fixture::raw(response).await;
        let result = fetch_catalog(&fixture_client(), redirect.url.clone(), &fixture_keys()).await;
        redirect.stop().await;
        target.stop().await;
        assert_eq!(
            result.unwrap_err().to_string(),
            "model_catalog_release_unavailable"
        );
    }

    #[test]
    fn release_catalog_is_pinned_to_this_builds_release_feed() {
        assert_eq!(
            release_catalog_url().unwrap().as_str(),
            format!(
                "https://adea.dev/releases/cortana/v{}/model-catalog-v1.json",
                env!("CARGO_PKG_VERSION")
            )
        );
    }

    #[tokio::test]
    async fn production_client_refuses_plaintext_catalog_transport() {
        let server = Fixture::start(fixture_body(), "200 OK").await;
        let result = fetch_catalog(
            &release_client().unwrap(),
            server.url.clone(),
            &fixture_keys(),
        )
        .await;
        server.stop().await;
        assert_eq!(
            result.unwrap_err().to_string(),
            "model_catalog_release_unavailable"
        );
    }

    #[tokio::test]
    async fn release_fetch_bounds_chunked_bodies_without_a_content_length() {
        let bytes = vec![b'x'; MAX_CATALOG_BYTES as usize + 1];
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n",
            bytes.len()
        )
        .into_bytes();
        response.extend(bytes);
        response.extend(b"\r\n0\r\n\r\n");
        let server = Fixture::raw(response).await;
        let result = fetch_catalog(&fixture_client(), server.url.clone(), &fixture_keys()).await;
        server.stop().await;
        assert_eq!(
            result.unwrap_err().to_string(),
            "model_catalog_release_too_large"
        );
    }

    #[tokio::test]
    async fn release_fetch_observes_the_transfer_deadline_for_a_stalled_body() {
        let server = Fixture::raw_with_stall(
            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nx".to_vec(),
            true,
        )
        .await;
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(200))
            .build()
            .unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            fetch_catalog(&client, server.url.clone(), &fixture_keys()),
        )
        .await;
        server.stop().await;
        assert_eq!(
            result
                .expect("the configured transfer deadline is observed")
                .unwrap_err()
                .to_string(),
            "model_catalog_release_unavailable"
        );
    }
}
