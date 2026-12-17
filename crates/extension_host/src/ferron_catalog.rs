use anyhow::{Result, bail, ensure};
use async_compression::futures::bufread::GzipEncoder;
use cloud_api_types::{ExtensionApiManifest, ExtensionMetadata, GetExtensionsResponse};
use extension::ExtensionManifest;
use futures::AsyncReadExt as _;
use http_client::{AsyncBody, HttpClient, HttpClientWithUrl, Response, Url};
use semver::Version;
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};

#[derive(Deserialize)]
struct Package {
    #[serde(skip)]
    archive_bytes: Option<&'static [u8]>,
    published_at: String,
    manifest: ExtensionManifest,
    files: BTreeMap<String, serde_json::Value>,
}

impl Package {
    fn metadata(&self) -> Result<ExtensionMetadata> {
        let manifest = &self.manifest;
        Ok(ExtensionMetadata {
            id: manifest.id.clone(),
            manifest: ExtensionApiManifest {
                name: manifest.name.clone(),
                version: manifest.version.clone(),
                authors: manifest.authors.clone(),
                description: manifest.description.clone(),
                repository: manifest.repository.clone().unwrap_or_default(),
                schema_version: Some(manifest.schema_version.0),
                wasm_api_version: manifest.lib.version.as_ref().map(ToString::to_string),
                provides: manifest.provides(),
            },
            published_at: self.published_at.parse()?,
            download_count: 0,
        })
    }

    async fn archive(&self) -> Result<Vec<u8>> {
        if let Some(bytes) = self.archive_bytes {
            return Ok(bytes.to_vec());
        }
        let mut archive = async_tar::Builder::new(Vec::new());
        let manifest = toml::to_string(&self.manifest)?;
        let entries = std::iter::once(("extension.toml", manifest)).chain(
            self.files
                .iter()
                .map(|(path, content)| (path.as_str(), content.to_string())),
        );
        for (path, data) in entries {
            let mut header = async_tar::Header::new_gnu();
            header.set_mode(0o644);
            header.set_size(data.len() as u64);
            archive
                .append_data(&mut header, path, data.as_bytes())
                .await?;
        }
        let bytes = archive.into_inner().await?;
        let mut compressed = Vec::new();
        GzipEncoder::new(bytes.as_slice())
            .read_to_end(&mut compressed)
            .await?;
        Ok(compressed)
    }
}

fn zed_catalog_url(url: &Url) -> Result<Url> {
    let parts = url.path().split('/').collect::<Vec<_>>();
    ensure!(
        matches!(
            parts.as_slice(),
            ["", "extensions"]
                | ["", "extensions", _]
                | ["", "extensions", _, "download"]
                | ["", "extensions", _, _, "download"]
        ) && parts.iter().skip(2).all(|part| !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.+".contains(&byte))),
        "Invalid extension catalog path"
    );
    let mut endpoint = Url::parse("https://api.zed.dev")?;
    endpoint.set_path(url.path());
    endpoint.set_query(url.query());
    Ok(endpoint)
}

pub(super) async fn get(
    client: &HttpClientWithUrl,
    url: Url,
    online: bool,
) -> Result<Response<AsyncBody>> {
    if client.zed_services_enabled() {
        return client.get(url.as_ref(), AsyncBody::empty(), true).await;
    }
    if online {
        let endpoint = zed_catalog_url(&url)?;
        return client
            .send(reqwest_client::extension_catalog_request(&endpoint)?)
            .await;
    }
    Ok(Response::new(local_response(&url).await?.into()))
}

fn packages() -> Result<Vec<Package>> {
    let mut packages: Vec<Package> =
        serde_json::from_str(include_str!("../../../ferron/catalog/packages.json"))?;
    packages.push(Package {
        published_at: "2026-12-17T00:00:00Z".into(),
        manifest: toml::from_str(include_str!("../../../ferron/catalog/toml/extension.toml"))?,
        archive_bytes: Some(include_bytes!(
            "../../../ferron/catalog/toml/toml-1.1.0.tar.gz"
        )),
        files: BTreeMap::new(),
    });
    packages
        .retain(|package| crate::schema_version_range().contains(&package.manifest.schema_version));
    Ok(packages)
}

pub(super) fn contains(id: &str) -> bool {
    static IDS: std::sync::LazyLock<HashSet<std::sync::Arc<str>>> =
        std::sync::LazyLock::new(|| match packages() {
            Ok(packages) => packages
                .into_iter()
                .map(|package| package.manifest.id)
                .collect(),
            Err(error) => {
                log::error!("Loading Ferron catalog: {error:#}");
                HashSet::new()
            }
        });
    IDS.contains(id)
}

async fn local_response(url: &Url) -> Result<Vec<u8>> {
    let mut releases = packages()?
        .into_iter()
        .map(|package| {
            let version = Version::parse(&package.manifest.version)?;
            Ok((version, package))
        })
        .collect::<Result<Vec<_>>>()?;
    releases.sort_by(|left, right| right.0.cmp(&left.0));

    let parts = url.path().split('/').collect::<Vec<_>>();
    let query = url.query_pairs().collect::<BTreeMap<_, _>>();
    let search = query
        .get("filter")
        .map(|value| value.trim().to_lowercase())
        .unwrap_or_default();
    let mut data = Vec::new();
    let mut seen = HashSet::new();
    for (_, package) in releases {
        let manifest = &package.manifest;
        let id = manifest.id.as_ref();
        match parts.as_slice() {
            ["", "extensions", requested, "download"] if *requested == id => {
                return package.archive().await;
            }
            ["", "extensions", requested, version, "download"]
                if *requested == id && *version == manifest.version.as_ref() =>
            {
                return package.archive().await;
            }
            ["", "extensions", "updates"] => {
                if !query
                    .get("ids")
                    .is_some_and(|ids| ids.split(',').any(|item| item == id))
                    || !seen.insert(manifest.id.clone())
                {
                    continue;
                }
            }
            ["", "extensions", requested] if *requested == id => {}
            ["", "extensions"] => {
                if !seen.insert(manifest.id.clone()) {
                    continue;
                }
                let fields = [
                    id,
                    &manifest.name,
                    manifest.description.as_deref().unwrap_or_default(),
                ];
                if !fields
                    .iter()
                    .any(|field| field.to_lowercase().contains(&search))
                {
                    continue;
                }
                if let Some(filter) = query.get("provides").filter(|value| !value.is_empty())
                    && !manifest
                        .provides()
                        .iter()
                        .any(|kind| filter.split(',').any(|item| item == kind.to_string()))
                {
                    continue;
                }
            }
            _ => continue,
        }
        data.push(package.metadata()?);
    }
    if parts.last() == Some(&"download") {
        bail!("Extension version unavailable in Ferron catalog");
    }
    ensure!(
        parts.get(1) == Some(&"extensions"),
        "Unknown Ferron catalog endpoint"
    );
    Ok(serde_json::to_vec(&GetExtensionsResponse { data })?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_compression::futures::bufread::GzipDecoder;
    use futures::executor::block_on;

    fn request(path: &str) -> Result<Vec<u8>> {
        block_on(local_response(&Url::parse(&format!(
            "https://ferron.invalid/extensions{path}"
        ))?))
    }

    fn list(path: &str) -> Result<Vec<ExtensionMetadata>> {
        Ok(serde_json::from_slice::<GetExtensionsResponse>(&request(path)?)?.data)
    }

    #[test]
    fn only_extension_routes_use_the_public_catalog() -> Result<()> {
        for path in [
            "/extensions?filter=go%2B",
            "/extensions/toml",
            "/extensions/toml/download",
            "/extensions/toml/1.1.0/download",
        ] {
            let url = Url::parse(&format!("https://ferron.invalid{path}"))?;
            assert_eq!(
                zed_catalog_url(&url)?.as_str(),
                format!("https://api.zed.dev{path}")
            );
        }
        for path in [
            "/users",
            "/extensions/../settings",
            "/extensions/a%2Fb",
            "/extensions/a/b/c",
        ] {
            assert!(
                zed_catalog_url(&Url::parse(&format!("https://ferron.invalid{path}"))?).is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn search_versions_and_updates() -> Result<()> {
        assert_eq!(list("")?.len(), 4);
        assert!(contains("toml"));
        assert!(!contains("unknown"));
        assert_eq!(request("/toml/download")?, request("/toml/1.1.0/download")?);
        assert_eq!(list("?provides=snippets")?.len(), 2);
        assert_eq!(list("?provides=themes&filter=CONTRAST")?.len(), 1);
        assert!(list("?filter=rust&provides=themes")?.is_empty());
        let versions = list("/ferron-rust-snippets")?;
        assert_eq!(
            versions
                .iter()
                .map(|item| item.manifest.version.to_string())
                .collect::<Vec<_>>(),
            ["1.1.0", "1.0.0"]
        );
        let updates = list("/updates?ids=other%2Cferron-rust-snippets")?;
        assert_eq!(updates.len(), 1);
        assert_eq!(
            updates.first().map(|item| item.manifest.version.as_ref()),
            Some("1.1.0")
        );
        assert!(request("/ferron-rust-snippets/2.0.0/download").is_err());
        assert!(request("/unknown/download").is_err());
        Ok(())
    }

    #[test]
    fn archives_round_trip() -> Result<()> {
        for package in packages()? {
            assert!(crate::is_version_compatible(
                release_channel::ReleaseChannel::Stable,
                &package.metadata()?
            ));
            let manifest = package.manifest;
            let bytes = request(&format!("/{}/{}/download", manifest.id, manifest.version))?;
            let destination = tempfile::tempdir()?;
            block_on(
                async_tar::Archive::new(GzipDecoder::new(bytes.as_slice()))
                    .unpack(destination.path()),
            )?;
            let parsed: ExtensionManifest = toml::from_str(&std::fs::read_to_string(
                destination.path().join("extension.toml"),
            )?)?;
            assert_eq!(parsed.id, manifest.id);
            assert_eq!(parsed.version, manifest.version);
            assert_eq!(parsed.provides(), manifest.provides());
            for (file, content) in package.files {
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&std::fs::read(
                        destination.path().join(file)
                    )?)?,
                    content
                );
            }
        }
        Ok(())
    }
}
