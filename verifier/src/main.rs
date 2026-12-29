// Offline, one-shot verification. The shipped recorder pins this binary by hash.
// Only the recorder performs network requests. No token, user store or GitHub CLI.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::Value;
use sigstore_verify::{
    trust_root::{TrustedRoot, SIGSTORE_PRODUCTION_TRUSTED_ROOT},
    types::Bundle,
    VerificationPolicy, Verifier,
};
use std::{
    env,
    fs::File,
    io::{self, Read},
};

const REPO: &str = "https://github.com/dollar1205/Flashback";
const ISSUER: &str = "https://token.actions.githubusercontent.com";
const PROJECT: &str = "1515783276";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn statement(bundle: &Value, tag: &str, hash: &str) -> Result<bool> {
    let payload = STANDARD.decode(
        bundle["dsseEnvelope"]["payload"]
            .as_str()
            .ok_or("no DSSE")?,
    )?;
    let s: Value = serde_json::from_slice(&payload)?;
    let wf = &s["predicate"]["buildDefinition"]["externalParameters"]["workflow"];
    Ok(s["_type"] == "https://in-toto.io/Statement/v1"
        && s["predicateType"] == "https://slsa.dev/provenance/v1"
        && wf["repository"] == REPO
        && wf["ref"] == format!("refs/tags/{tag}")
        && wf["path"] == ".github/workflows/release.yml"
        && s["subject"].as_array().is_some_and(|subjects| {
            subjects
                .iter()
                .any(|v| v["name"] == "Flashback.exe" && v["digest"]["sha256"] == hash)
        }))
}
fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let file = args.next().ok_or("no artifact")?;
    let tag = args
        .next()
        .ok_or("no tag")?
        .into_string()
        .map_err(|_| "tag")?;
    let hash = args
        .next()
        .ok_or("no digest")?
        .into_string()
        .map_err(|_| "digest")?;
    let mut data = vec![];
    io::stdin()
        .lock()
        .take(2 * 1024 * 1024 + 1)
        .read_to_end(&mut data)?;
    if data.len() > 2 * 1024 * 1024 {
        return Err("oversized attestation".into());
    }
    let response: Value = serde_json::from_slice(&data)?;
    let root = TrustedRoot::from_json(SIGSTORE_PRODUCTION_TRUSTED_ROOT)?;
    let verifier = Verifier::new(&root)?;
    let reference = format!("refs/tags/{tag}");
    let identity = format!("{REPO}/.github/workflows/release.yml@{reference}");
    let policy = VerificationPolicy::new(identity.as_str(), ISSUER);
    for candidate in response["attestations"]
        .as_array()
        .ok_or("no attestations")?
        .iter()
        .take(16)
    {
        let raw = &candidate["bundle"];
        if !statement(raw, &tag, &hash).unwrap_or(false) {
            continue;
        }
        let Ok(bundle) = Bundle::from_json(&raw.to_string()) else {
            continue;
        };
        let result = match verifier.verify_reader(File::open(&file)?, &bundle, &policy) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("{e}");
                continue;
            }
        };
        if let Some(cert) = result.certificate() {
            let ci = &cert.ci_claims;
            if result.certificate_verified()
                && result.tlog_verified()
                && result.identity_policy_checked()
                && ci.runner_environment.as_deref() == Some("github-hosted")
                && ci.source_repository_uri.as_deref() == Some(REPO)
                && ci.source_repository_identifier.as_deref() == Some(PROJECT)
                && ci.source_repository_ref.as_deref() == Some(reference.as_str())
            {
                return Ok(());
            }
        }
    }
    Err("no matching signed build provenance".into())
}
