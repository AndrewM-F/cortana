//! Sign the App Library add-on manifest for one release artifact.
//!
//!   sign-addon-manifest <signing-key.json> <artifact> <version> <manifest-out>
//!
//! The private key is read from `CORTANA_ADDON_SIGNING_KEY` (Ed25519 PKCS#8
//! PEM) and is never written or printed. The manifest is written only after it
//! verifies against the public key in `<signing-key.json>`, so an unset public
//! key or a different private key writes nothing.

use std::{fs, io::Write};

use anyhow::{Context, Result, bail};
use cortana_core::addon::{
    AddonSigningKeyConfig, sign_artifact_manifest, signing_key_from_pkcs8_pem,
};
use zeroize::Zeroizing;

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [config, artifact, version, out] = arguments.as_slice() else {
        bail!("usage: sign-addon-manifest <signing-key.json> <artifact> <version> <manifest-out>");
    };
    let config: AddonSigningKeyConfig =
        serde_json::from_slice(&fs::read(config).with_context(|| format!("reading {config}"))?)
            .with_context(|| format!("parsing {config}"))?;
    let pem = Zeroizing::new(
        std::env::var("CORTANA_ADDON_SIGNING_KEY")
            .ok()
            .filter(|value| !value.is_empty())
            .context("CORTANA_ADDON_SIGNING_KEY is not set")?,
    );
    let signing_key = signing_key_from_pkcs8_pem(&pem)?;
    let bytes = fs::read(artifact).with_context(|| format!("reading {artifact}"))?;
    let signed = sign_artifact_manifest(&bytes, version, &config, &signing_key)
        .with_context(|| format!("signing the manifest with key {}", config.key_id))?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(out)
        .with_context(|| format!("creating {out}"))?;
    file.write_all(&serde_json::to_vec_pretty(&signed)?)?;
    file.write_all(b"\n")?;
    println!("{} {out}", signed.manifest.artifact_digest);
    Ok(())
}
