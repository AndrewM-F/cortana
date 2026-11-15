//! Sign a model catalog using the configured Cortana add-on release key.
//!
//!   sign-model-catalog <signing-key.json> <catalog.json> <signed-catalog-out>
//!
//! The private key comes from `CORTANA_ADDON_SIGNING_KEY` (Ed25519 PKCS#8 PEM)
//! and is never written or printed. Output is created only when the signing key
//! matches the public key config and the catalog passes strict validation.

use std::{fs, io::Write};

use anyhow::{Context, Result, bail};
use cortana_core::{
    addon::{AddonSigningKeyConfig, signing_key_from_pkcs8_pem},
    model_catalog::{ModelCatalog, sign_model_catalog},
};
use zeroize::Zeroizing;

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [config_path, catalog_path, out_path] = arguments.as_slice() else {
        bail!("usage: sign-model-catalog <signing-key.json> <catalog.json> <signed-catalog-out>");
    };
    let config: AddonSigningKeyConfig = serde_json::from_slice(
        &fs::read(config_path).with_context(|| format!("reading {config_path}"))?,
    )
    .with_context(|| format!("parsing {config_path}"))?;
    let pem = Zeroizing::new(
        std::env::var("CORTANA_ADDON_SIGNING_KEY")
            .ok()
            .filter(|value| !value.is_empty())
            .context("CORTANA_ADDON_SIGNING_KEY is not set")?,
    );
    let signing_key = signing_key_from_pkcs8_pem(&pem)?;
    let catalog: ModelCatalog = serde_json::from_slice(
        &fs::read(catalog_path).with_context(|| format!("reading {catalog_path}"))?,
    )
    .with_context(|| format!("parsing {catalog_path}"))?;
    let signed = sign_model_catalog(catalog, &config, &signing_key)
        .with_context(|| format!("signing catalog with key {}", config.key_id))?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(out_path)
        .with_context(|| format!("creating {out_path}"))?;
    file.write_all(&serde_json::to_vec_pretty(&signed)?)?;
    file.write_all(b"\n")?;
    println!("{} {out_path}", signed.catalog.digest());
    Ok(())
}
