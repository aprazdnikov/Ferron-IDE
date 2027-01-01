use anyhow::{Result, ensure};
use ring::signature;
use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Seek},
};
use util::command::{Stdio, new_command};

use super::{SOURCE, VERSION};

pub(super) fn release_key() -> Option<[u8; 32]> {
    let encoded = option_env!("FERRON_HUB_PUBLIC_KEY_HEX")?;
    if !lower_hex(encoded, 64) {
        return None;
    }
    let mut key = [0; 32];
    for (byte, pair) in key.iter_mut().zip(encoded.as_bytes().chunks_exact(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    (key != [0; 32]).then_some(key)
}
const NAME: &str = "agent-hub-x86_64-unknown-linux-gnu.deb";
const TARGET: &str = "x86_64-unknown-linux-gnu";
const MAX_MANIFEST: usize = 256 * 1024;
const MAX_PACKAGE: usize = 256 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    version: String,
    source: String,
    revision: String,
    artifacts: Vec<Artifact>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    target: String,
    kind: String,
    name: String,
    size: usize,
    sha256: String,
    ipc: Vec<String>,
}

fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn authenticate(key: &[u8; 32], bytes: &[u8], signed: &[u8]) -> Result<Artifact> {
    ensure!(bytes.len() <= MAX_MANIFEST && signed.len() == 64);
    signature::UnparsedPublicKey::new(&signature::ED25519, key)
        .verify(bytes, signed)
        .map_err(|_| anyhow::anyhow!("Invalid Hub signature"))?;
    let manifest: Manifest = serde_json::from_slice(bytes)?;
    ensure!(
        manifest.schema == 1
            && manifest.source == SOURCE
            && manifest.version == VERSION
            && lower_hex(&manifest.revision, 40)
    );
    let mut candidates = manifest
        .artifacts
        .into_iter()
        .filter(|item| item.name == NAME || (item.target == TARGET && item.kind == "deb"));
    let item = candidates
        .next()
        .ok_or_else(|| anyhow::anyhow!("Missing Hub package"))?;
    ensure!(
        candidates.next().is_none()
            && item.target == TARGET
            && item.name == NAME
            && item.kind == "deb"
    );
    ensure!((1..=MAX_PACKAGE).contains(&item.size) && lower_hex(&item.sha256, 64));
    ensure!(item.ipc.iter().any(|version| version == "1.9"));
    Ok(item)
}

pub(super) struct Verified {
    file: File,
    pub(super) digest: String,
}

fn buffer() -> Result<File> {
    Ok(File::from(memfd_create(
        NAME,
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?))
}

fn freeze(mut file: File, limit: usize) -> Result<File> {
    fcntl_add_seals(
        &file,
        SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL,
    )?;
    ensure!(file.metadata()?.len() <= limit as u64);
    file.rewind()?;
    Ok(file)
}

fn verify_package(item: Artifact, mut file: File) -> Result<Verified> {
    // Hash the sealed object itself, then pass the same descriptor to dpkg.
    let mut digest = Sha256::new();
    ensure!(std::io::copy(&mut file, &mut digest)? == item.size as u64);
    ensure!(format!("{:x}", digest.finalize()) == item.sha256);
    file.rewind()?;
    Ok(Verified {
        file,
        digest: item.sha256,
    })
}

async fn fetch(name: &str, limit: usize) -> Result<File> {
    let file = buffer()?;
    let output = new_command("/usr/bin/curl")
        .env_clear()
        .args([
            "-q",
            "--fail",
            "--silent",
            "--location",
            "--max-redirs",
            "4",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            "120",
            "--max-filesize",
            &limit.to_string(),
            &format!("{SOURCE}/releases/download/v{VERSION}/{name}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::from(file.try_clone()?))
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await?;
    ensure!(output.success());
    freeze(file, limit)
}

pub(super) async fn download(key: [u8; 32]) -> Result<Verified> {
    let mut bytes = Vec::new();
    fetch("agent-hub-manifest.json", MAX_MANIFEST)
        .await?
        .read_to_end(&mut bytes)?;
    let mut signed = Vec::new();
    fetch("agent-hub-manifest.json.sig", 64)
        .await?
        .read_to_end(&mut signed)?;
    let item = authenticate(&key, &bytes, &signed)?;
    let package = fetch(NAME, item.size).await?;
    verify_package(item, package)
}

fn verify_installed(query: std::io::Result<std::process::Output>) -> Result<()> {
    // Only a missing pkexec should trigger the UI's missing-installer prompt.
    let output = query.map_err(|error| anyhow::anyhow!("dpkg-query failed: {error}"))?;
    ensure!(output.status.success());
    ensure!(output.stdout == format!("install ok installed\t{VERSION}\n").as_bytes());
    Ok(())
}

impl Verified {
    pub(super) async fn open(self) -> Result<()> {
        // The installer inherits the sealed descriptor even if the IDE exits.
        let status = new_command("/usr/bin/pkexec")
            .args([
                "/usr/bin/dpkg",
                "--refuse-downgrade",
                "--install",
                "/proc/self/fd/0",
            ])
            .stdin(Stdio::from(self.file))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await?;
        ensure!(status.success());
        // dpkg can skip a downgrade and still exit successfully.
        let query = new_command("/usr/bin/dpkg-query")
            .env_clear()
            .args([
                "--show",
                "--showformat=${Status}\t${Version}\n",
                "agent-hub",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .await;
        verify_installed(query)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use serde_json::json;
    use std::io::Write;

    fn query_output(code: i32, stdout: &str) -> std::process::Output {
        use std::os::unix::process::ExitStatusExt;
        std::process::Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        }
    }

    #[test]
    fn exact_installed_release_is_accepted_on_install_and_reinstall() -> Result<()> {
        let installed = format!("install ok installed\t{VERSION}\n");
        verify_installed(Ok(query_output(0, &installed)))?;
        verify_installed(Ok(query_output(0, &installed)))
    }

    #[test]
    fn successful_exit_cannot_hide_incomplete_install_or_skipped_downgrade() {
        for status in [
            "install ok unpacked",
            "install ok half-configured",
            "install reinstreq installed",
            "deinstall ok config-files",
        ] {
            assert!(
                verify_installed(Ok(query_output(0, &format!("{status}\t{VERSION}\n")))).is_err()
            );
        }
        for version in ["1.5.0", "1.6.0", "1.6.1", "1.7.0", "1.8.0", "1.7.1-1", ""] {
            assert!(
                verify_installed(Ok(query_output(
                    0,
                    &format!("install ok installed\t{version}\n")
                )))
                .is_err()
            );
        }
        let installed = format!("install ok installed\t{VERSION}\n");
        assert!(verify_installed(Ok(query_output(0, ""))).is_err());
        assert!(verify_installed(Ok(query_output(0, &installed.repeat(2)))).is_err());
    }

    #[test]
    fn failed_or_missing_query_cannot_confirm_installation() {
        let installed = format!("install ok installed\t{VERSION}\n");
        assert!(verify_installed(Ok(query_output(1, &installed))).is_err());
        let error =
            verify_installed(Err(std::io::ErrorKind::NotFound.into())).expect_err("missing query");
        assert!(error.downcast_ref::<std::io::Error>().is_none());
    }

    fn seal(item: Artifact, bytes: &[u8]) -> Result<Verified> {
        let mut file = buffer()?;
        file.write_all(bytes)?;
        verify_package(item, freeze(file, MAX_PACKAGE)?)
    }

    #[test]
    fn only_a_unique_signed_deb_for_this_release_can_be_handed_off() -> Result<()> {
        let signer = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).expect("test signer");
        let key = signer.public_key().as_ref().try_into()?;
        let data = b"synthetic package";
        let item = json!({"name":NAME,"target":TARGET,"kind":"deb","ipc":(0..10).map(|minor|format!("1.{minor}")).collect::<Vec<_>>(),"size":data.len(),"sha256":format!("{:x}",Sha256::digest(data))});
        let signed = |value: &serde_json::Value| {
            let bytes = serde_json::to_vec(value)?;
            authenticate(&key, &bytes, signer.sign(&bytes).as_ref())
        };
        let manifest = json!({"schema":1,"version":VERSION,"source":SOURCE,"revision":"a".repeat(40),"artifacts":[item]});
        let bytes = serde_json::to_vec(&manifest)?;
        assert!(authenticate(&[0; 32], &bytes, signer.sign(&bytes).as_ref()).is_err());
        assert!(authenticate(&key, &bytes, &[0; 64]).is_err());
        for (field, value) in [
            ("version", "1.5.0"),
            ("source", "https://example.invalid"),
            ("revision", "bad"),
        ] {
            let mut changed = manifest.clone();
            changed[field] = json!(value);
            assert!(signed(&changed).is_err());
        }
        for (field, value) in [
            ("name", json!("../x.deb")),
            ("kind", json!("binary")),
            ("target", json!("other")),
            ("ipc", json!(["2.0"])),
            ("size", json!(0)),
            ("sha256", json!("bad")),
        ] {
            let mut changed = manifest.clone();
            changed["artifacts"][0][field] = value;
            assert!(signed(&changed).is_err());
        }
        let mut extended = manifest.clone();
        extended["artifacts"][0]["ipc"] = json!(["1.9", "1.10"]);
        signed(&extended)?;
        let mut duplicate = manifest.clone();
        duplicate["artifacts"] = json!([item, item]);
        assert!(signed(&duplicate).is_err());
        assert!(seal(signed(&manifest)?, b"synthetic packagE").is_err());
        assert!(seal(signed(&manifest)?, b"short").is_err());
        let mut verified = seal(signed(&manifest)?, data)?;
        assert!(verified.file.write_all(b"replacement").is_err());
        assert!(verified.file.set_len(0).is_err());
        Ok(())
    }
}
