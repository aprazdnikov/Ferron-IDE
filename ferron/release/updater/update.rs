use anyhow::{Context, Result, bail, ensure};
use async_process::Command;
use futures_lite::future::block_on;
use ring::{digest, signature};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    env, fs,
    io::Read,
    path::{Path, PathBuf},
};

const RELEASES: &str = "https://github.com/aprazdnikov/Ferron-IDE/releases";
const MAX_BYTES: u64 = 2_000_000_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    version: String,
    files: BTreeMap<String, Artifact>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    size: u64,
    sha256: String,
}

fn version(value: &str) -> Result<[u32; 4]> {
    let (core, revision) = value.split_once('-').context("Missing Ferron revision")?;
    let mut parts = core.split('.');
    let mut numbers = [0; 4];
    for number in numbers.iter_mut().take(3) {
        *number = parts.next().context("Incomplete version")?.parse()?;
    }
    let [major, minor, patch, _] = numbers;
    let revision: u32 = revision.parse()?;
    ensure!(
        revision > 0 && value == format!("{major}.{minor}.{patch}-{revision}"),
        "Invalid version"
    );
    Ok([major, minor, patch, revision])
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn public_key() -> Result<&'static [u8]> {
    include_bytes!("public.der")
        .strip_prefix(&[
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0,
        ])
        .filter(|key| key.len() == 32)
        .context("Invalid embedded Ed25519 public key")
}

fn authenticate(key: &[u8], message: &[u8], signed: &[u8]) -> Result<Manifest> {
    signature::UnparsedPublicKey::new(&signature::ED25519, key)
        .verify(message, signed)
        .map_err(|_| anyhow::anyhow!("Invalid Ferron update signature"))?;
    let manifest: Manifest = serde_json::from_slice(message)?;
    ensure!(manifest.schema == 1, "Unsupported manifest schema");
    version(&manifest.version)?;
    Ok(manifest)
}

fn download(relative: &str, path: &Path, limit: u64) -> Result<()> {
    ensure!(limit > 0 && limit <= MAX_BYTES, "Invalid download size");
    let status = block_on(
        Command::new(if cfg!(windows) { "curl.exe" } else { "curl" })
            .args([
                "-q",
                "--fail",
                "--show-error",
                "--silent",
                "--location",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--connect-timeout",
                "10",
                "--max-time",
                "600",
                "--max-filesize",
            ])
            .arg(limit.to_string())
            .arg("--output")
            .arg(path)
            .arg(format!("{RELEASES}/{relative}"))
            .status(),
    )
    .context("Cannot start curl")?;
    ensure!(
        status.success() && path.metadata()?.len() <= limit,
        "Cannot download {relative}"
    );
    Ok(())
}

fn verify(path: &Path, expected: &Artifact) -> Result<()> {
    let mut file = fs::File::open(path)?;
    ensure!(
        file.metadata()?.len() == expected.size,
        "Wrong installer size"
    );
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buffer = [0; 65536];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    ensure!(
        hex(hash.finish().as_ref()) == expected.sha256,
        "Wrong installer checksum"
    );
    Ok(())
}

fn package_name(release: &str, mode: &str) -> Result<String> {
    version(release)?;
    Ok(match (env::consts::OS, env::consts::ARCH, mode) {
        ("linux", "x86_64", "deb") => format!("ferron_{release}_amd64.deb"),
        ("linux", "x86_64", "appimage") => format!("ferron-{release}-linux-x86_64.AppImage"),
        ("linux", "x86_64", "archive") => format!("ferron-{release}-linux-x86_64.tar.gz"),
        ("windows", "x86_64", "setup") => format!("Ferron-{release}-windows-x86_64.exe"),
        ("macos", arch @ ("aarch64" | "x86_64"), "pkg") => {
            format!("Ferron-{release}-macos-{arch}.pkg")
        }
        _ => bail!("Unsupported installation: {mode}"),
    })
}

fn update(
    current: &str,
    mode: &str,
    key: &[u8],
    install: bool,
    fetch: impl Fn(&str, &Path, u64) -> Result<()>,
) -> Result<Option<PathBuf>> {
    let temporary = tempfile::tempdir()?;
    let message = temporary.path().join("manifest");
    let signed = temporary.path().join("signature");
    fetch("latest/download/ferron-update.json", &message, 65536)?;
    fetch("latest/download/ferron-update.sig", &signed, 64)?;
    let manifest = authenticate(key, &fs::read(message)?, &fs::read(signed)?)?;
    let release = &manifest.version;
    if version(release)? <= version(current)? {
        println!("Ferron {current}: no newer version");
        return Ok(None);
    }
    let name = package_name(release, mode)?;
    let artifact = manifest
        .files
        .get(&name)
        .context("No compatible installer")?;
    ensure!(
        (1..=MAX_BYTES).contains(&artifact.size),
        "Invalid package size"
    );
    println!("Ferron {current} -> {release} ({name})");
    if !install {
        return Ok(None);
    }
    let staged = temporary.path().join(&name);
    fetch(
        &format!("download/v{release}/{name}"),
        &staged,
        artifact.size,
    )?;
    verify(&staged, artifact)?;
    fs::remove_file(temporary.path().join("manifest"))?;
    fs::remove_file(temporary.path().join("signature"))?;
    Ok(Some(temporary.keep().join(name)))
}

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let install = match args.next().as_deref() {
        Some("--check-update") => false,
        Some("--update") => true,
        _ => bail!("Use --check-update or --update"),
    };
    let mode = match args.next().as_deref() {
        Some("--appimage") if cfg!(target_os = "linux") => "appimage",
        None if cfg!(target_os = "windows") => "setup",
        None if cfg!(target_os = "macos") => "pkg",
        None => {
            let executable = env::current_exe()?;
            let path = executable
                .parent()
                .and_then(Path::parent)
                .context("Missing installation root")?
                .join("share/doc/ferron/installed-by-dpkg");
            if path.exists() { "deb" } else { "archive" }
        }
        _ => bail!("Invalid installation mode"),
    };
    ensure!(args.next().is_none(), "Unexpected argument");
    let key = public_key()?;
    let current = option_env!("RELEASE_VERSION").context("Missing package version")?;
    if let Some(path) = update(current, mode, key, install, download).context(
        "No verified release available. See https://github.com/aprazdnikov/Ferron-IDE/releases",
    )? {
        println!("Verified: {}", path.display());
        match mode {
            "setup" => {
                Command::new(path).spawn()?;
            }
            "pkg" => {
                ensure!(
                    block_on(Command::new("/usr/bin/open").arg(path).status())?.success(),
                    "Cannot open Installer"
                );
            }
            "deb" => {
                ensure!(
                    block_on(
                        Command::new("sudo")
                            .args(["apt", "install"])
                            .arg(path)
                            .status()
                    )?
                    .success(),
                    "Installation failed"
                );
            }
            _ => {
                let downloads =
                    PathBuf::from(env::var_os("HOME").context("Missing HOME")?).join("Downloads");
                fs::create_dir_all(&downloads)?;
                let dest = downloads.join(path.file_name().context("Missing filename")?);
                let mut file = tempfile::NamedTempFile::new_in(&downloads)?;
                std::io::copy(&mut fs::File::open(&path)?, &mut file)?;
                #[cfg(unix)]
                if mode == "appimage" {
                    use std::os::unix::fs::PermissionsExt;
                    file.as_file()
                        .set_permissions(fs::Permissions::from_mode(0o755))?;
                }
                file.persist_noclobber(&dest)?;
                fs::remove_file(&path)?;
                fs::remove_dir(path.parent().context("Missing staging directory")?)?;
                println!("Open {} to switch versions", dest.display());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    #[test]
    fn monotonic_versions() -> Result<()> {
        assert!(version("1.32.0-10")? > version("1.32.0-9")?);
        for bad in [
            "1.0",
            "1.2.3-0",
            "1.2.3-01",
            "1.2.3.4-1",
            "../x",
            "1.2.3-1+dev",
        ] {
            assert!(version(bad).is_err());
        }
        Ok(())
    }

    #[test]
    fn signed_update() -> Result<()> {
        let keys = Ed25519KeyPair::from_seed_unchecked(&[7; 32])
            .map_err(|_| anyhow::anyhow!("Test key"))?;
        let key = keys.public_key().as_ref();
        assert_eq!(public_key()?.len(), 32);
        let mode = if cfg!(windows) {
            "setup"
        } else if cfg!(target_os = "macos") {
            "pkg"
        } else {
            "deb"
        };
        let name = package_name("1.33.0-2", mode)?;
        let payload = b"installer";
        let message = serde_json::to_vec(
            &serde_json::json!({"schema":1,"version":"1.33.0-2","files":{
                (name.clone()):{"size":payload.len(),"sha256":hex(digest::digest(&digest::SHA256,payload).as_ref())}
            }}),
        )?;
        let signed = keys.sign(&message);
        assert!(authenticate(key, b"{}", signed.as_ref()).is_err());
        assert!(authenticate(&[0; 32], &message, signed.as_ref()).is_err());
        let fetch = |relative: &str, path: &Path, _: u64| -> Result<()> {
            match relative {
                "latest/download/ferron-update.json" => fs::write(path, &message)?,
                "latest/download/ferron-update.sig" => fs::write(path, signed.as_ref())?,
                _ => bail!("Unexpected package download"),
            }
            Ok(())
        };
        for (current, install) in [
            ("1.33.0-1", false),
            ("1.33.0-2", true),
            ("1.33.0-3", true),
            ("1.33.0-4", true),
        ] {
            assert!(update(current, mode, key, install, fetch)?.is_none());
        }
        for content in [b"bad".as_slice(), b"malicious", payload] {
            let result = update("1.33.0-1", mode, key, true, |relative, path, limit| {
                if relative == format!("download/v1.33.0-2/{name}") {
                    assert_eq!(limit, payload.len() as u64);
                    fs::write(path, content)?;
                    return Ok(());
                }
                fetch(relative, path, limit)
            });
            if content != payload {
                assert!(result.is_err());
                continue;
            }
            let stored = result?.context("No installer")?;
            assert_eq!(fs::read(&stored)?, payload);
            fs::remove_file(&stored)?;
            fs::remove_dir(stored.parent().context("No parent")?)?;
        }
        Ok(())
    }
}
