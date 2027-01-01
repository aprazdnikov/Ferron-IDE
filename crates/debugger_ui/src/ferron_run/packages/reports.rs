use super::{Operation, Provider, Request, jvm};
use anyhow::{Context as _, Result, ensure};
use futures::AsyncReadExt;
use http_client::{AsyncBody, HttpClient};
use serde_json::Value;

impl Provider {
    pub(super) fn jvm(self) -> bool {
        matches!(
            self,
            Self::Maven | Self::Gradle | Self::GradleKts | Self::Catalog
        )
    }
    pub(super) fn report(self, operation: Operation) -> Result<Vec<String>> {
        use Provider::*;
        let tree = operation == Operation::Tree;
        let args = &match (self, tree) {
            (Npm, true) => vec!["ls", "--all", "--ignore-scripts"],
            (Npm, false) => vec!["outdated", "--ignore-scripts"],
            (Pnpm, true) => vec!["list", "--depth", "Infinity"],
            (Pnpm, false) => vec!["outdated"],
            (Yarn, true) => vec!["list", "--non-interactive", "--no-color"],
            (Yarn, false) => vec!["outdated", "--non-interactive", "--no-color", "--json"],
            (Cargo, true) => vec!["tree", "--locked", "--offline"],
            (Cargo, false) => vec!["update", "--dry-run", "--color", "never"],
            (Go, true) => vec!["mod", "graph"],
            (Go, false) => vec![
                "list",
                "-mod=readonly",
                "-u",
                "-m",
                "-f",
                "{{if .Update}}{{.Path}} {{.Version}} → {{.Update.Version}}{{end}}",
                "all",
            ],
            (Pip, false) => vec![
                "-I",
                "-m",
                "pip",
                "--require-virtualenv",
                "--disable-pip-version-check",
                "list",
                "--local",
                "--outdated",
            ],
            (Pip, true) => vec![
                "-I",
                "-c",
                r#"from importlib.metadata import distributions
for package in sorted(distributions(), key=lambda p:p.name.lower()):
    print(package.name, package.version)
    for dependency in package.requires or []:
        print('  └─', dependency)"#,
            ],
            (Uv, true) => vec!["tree", "--locked", "--no-color"],
            (Uv, false) => vec!["tree", "--locked", "--outdated", "--no-color"],
            (Poetry, true) => vec!["show", "--tree", "--no-ansi"],
            (Poetry, false) => vec!["show", "--outdated", "--no-ansi"],
            (Maven, true) => vec!["--batch-mode", "--no-transfer-progress", "dependency:tree"],
            (Gradle | GradleKts | Catalog, true) => {
                vec!["dependencies", "--console=plain", "--quiet"]
            }
            _ => vec![],
        };
        Ok(args.iter().map(|arg| arg.to_string()).collect())
    }

    pub(super) fn additional_args(
        self,
        operation: Operation,
        name: &str,
        version: &str,
    ) -> Result<Vec<String>> {
        use Operation::*;
        use Provider::*;
        if self.jvm() {
            ensure!(
                !matches!(operation, Install | Update) || !version.is_empty(),
                "Use a literal version"
            );
            return Ok(vec![name.into(), version.into()]);
        }
        let target = if version.is_empty() {
            name.to_owned()
        } else if matches!(self, Uv | Poetry) {
            format!("{name}=={version}")
        } else {
            format!("{name}@{version}")
        };
        let args = match (self, operation) {
            (_, Search) => vec![name],
            (Pnpm, List) => vec!["list", "--json", "--depth", "0"],
            (Pnpm, Install) => vec!["add", "--ignore-scripts", &target],
            (Pnpm, Update) => vec!["update", "--ignore-scripts", &target],
            (Pnpm, Remove) => vec!["remove", "--config.ignore-scripts=true", name],
            (Yarn, List) => vec!["list", "--depth=0", "--json", "--non-interactive"],
            (Yarn, Install) => vec!["add", "--ignore-scripts", "--non-interactive", &target],
            (Yarn, Update) => vec!["upgrade", "--ignore-scripts", "--non-interactive", &target],
            (Yarn, Remove) => vec!["remove", "--ignore-scripts", "--non-interactive", name],
            (Uv, List) => vec!["pip", "list", "--format=json"],
            (Uv, Update) if version.is_empty() => vec!["sync", "--upgrade-package", name],
            (Uv, Install | Update) => vec!["add", &target],
            (Uv, Remove) => vec!["remove", name],
            (Poetry, List) => vec!["show", "--format=json", "--no-ansi"],
            (Poetry, Update) if version.is_empty() => vec!["update", name, "--no-interaction"],
            (Poetry, Install | Update) => vec!["add", &target, "--no-interaction"],
            (Poetry, Remove) => vec!["remove", name, "--no-interaction"],
            _ => anyhow::bail!("Unsupported dependency declaration"),
        };
        Ok(args.into_iter().map(str::to_owned).collect())
    }
}

pub(super) fn node_list(provider: Provider, output: &str) -> Result<Vec<(String, String)>> {
    let mut rows = Vec::new();
    if provider == Provider::Pnpm {
        let data: Vec<Value> = serde_json::from_str(output)?;
        for project in data {
            for group in ["dependencies", "devDependencies", "optionalDependencies"] {
                if let Some(packages) = project[group].as_object() {
                    for (name, package) in packages {
                        rows.push((
                            name.clone(),
                            package["version"].as_str().unwrap_or("—").to_owned(),
                        ));
                    }
                }
            }
        }
    } else {
        for line in output.lines().filter(|line| !line.trim().is_empty()) {
            let data: Value = serde_json::from_str(line)?;
            if let Some(trees) = data["data"]["trees"].as_array() {
                for tree in trees {
                    if let Some((name, version)) =
                        tree["name"].as_str().and_then(|name| name.rsplit_once('@'))
                    {
                        rows.push((name.into(), version.into()));
                    }
                }
            }
        }
    }
    rows.sort();
    rows.dedup();
    Ok(rows)
}

async fn fetch(client: &dyn HttpClient, url: &str) -> Result<String> {
    let response = client.get(url, AsyncBody::default(), true).await?;
    ensure!(response.status().is_success(), "HTTP {}", response.status());
    let mut text = String::new();
    response
        .into_body()
        .take(4_194_305)
        .read_to_string(&mut text)
        .await?;
    ensure!(text.len() <= 4_194_304, "Manifest too large");
    Ok(text)
}

async fn releases(client: &dyn HttpClient, name: &str) -> Result<Vec<String>> {
    ensure!(jvm::coordinate(name), "Invalid package name");
    let (group, artifact) = name.split_once(':').context("Invalid package name")?;
    let url = format!(
        "https://repo.maven.apache.org/maven2/{group}/{artifact}/maven-metadata.xml",
        group = group.replace('.', "/")
    );
    let xml = fetch(client, &url).await?;
    let doc = roxmltree::Document::parse(&xml)?;
    Ok(doc
        .descendants()
        .filter(|node| node.has_tag_name("version"))
        .filter_map(|node| node.text().map(str::to_owned))
        .collect())
}

fn numeric(version: &str) -> Option<Vec<u64>> {
    let mut parts = version
        .split('.')
        .map(|part| part.parse().ok())
        .collect::<Option<Vec<_>>>()?;
    while parts.last() == Some(&0) {
        parts.pop();
    }
    Some(parts)
}

pub(super) async fn registry(
    request: &Request,
    client: &dyn HttpClient,
) -> Result<Vec<(String, String)>> {
    use Provider::*;
    let provider = request.target.provider;
    if request.operation == Operation::Outdated {
        let mut rows = Vec::new();
        let text = request.read_manifest()?;
        for (name, current) in jvm::list(provider, &text)? {
            if !jvm::coordinate(&name) {
                continue;
            }
            let Some(number) = numeric(&current) else {
                continue;
            };
            let versions = releases(client, &name).await?;
            if let Some((_, latest)) = versions
                .into_iter()
                .filter_map(|version| Some((numeric(&version)?, version)))
                .filter(|(candidate, _)| candidate > &number)
                .max()
            {
                rows.push((name, format!("{current} → {latest}")));
            }
        }
        return Ok(rows);
    }
    let name = request.args.first().context("Invalid package name")?;
    let versions = match provider {
        Uv | Poetry => {
            let url = format!("https://pypi.org/pypi/{name}/json");
            let data: Value = serde_json::from_str(&fetch(client, &url).await?)?;
            vec![
                data["info"]["version"]
                    .as_str()
                    .context("No packages found")?
                    .to_owned(),
            ]
        }
        Pnpm | Yarn => {
            let url = format!(
                "https://registry.npmjs.org/{}/latest",
                name.replace('/', "%2F")
            );
            let data: Value = serde_json::from_str(&fetch(client, &url).await?)?;
            vec![
                data["version"]
                    .as_str()
                    .context("No packages found")?
                    .to_owned(),
            ]
        }
        _ => releases(client, name).await?,
    };
    Ok(versions
        .into_iter()
        .rev()
        .map(|version| (name.clone(), version))
        .collect())
}

pub(super) fn yarn_outdated(
    code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> Result<Vec<(String, String)>> {
    let warning = stderr.strip_prefix("(node:").and_then(|text| text.split_once(") ")).is_some_and(|(pid, message)| {
        pid.parse::<u32>().is_ok() && message.lines().eq([
            "[DEP0169] DeprecationWarning: `url.parse()` behavior is not standardized and prone to errors that have security implications. Use the WHATWG URL API instead. CVEs are not issued for `url.parse()` vulnerabilities.",
            "(Use `node --trace-deprecation ...` to show where the warning was created)",
        ])
    });
    ensure!(
        stderr.is_empty() || warning,
        "Yarn outdated ({code:?}): {}",
        stderr.chars().take(500).collect::<String>()
    );
    if code == Some(0) && stdout.trim().is_empty() {
        return Ok(Vec::new());
    }
    ensure!(code == Some(1), "Unexpected Yarn outdated status {code:?}");
    let mut lines = stdout.lines();
    let mut table: Value = serde_json::from_str(lines.next().context("Missing Yarn report")?)?;
    if table["type"] == "info"
        && table["data"]
            .as_str()
            .is_some_and(|text| text.starts_with("Color legend :"))
    {
        table = serde_json::from_str(lines.next().context("Missing Yarn table")?)?;
    }
    let head = [
        "Package",
        "Current",
        "Wanted",
        "Latest",
        "Package Type",
        "URL",
    ];
    ensure!(
        lines.next().is_none()
            && table["type"] == "table"
            && table["data"]["head"] == serde_json::json!(head),
        "Invalid Yarn outdated table"
    );
    let body = table["data"]["body"]
        .as_array()
        .filter(|rows| !rows.is_empty())
        .context("Missing Yarn outdated rows")?;
    let mut rows = vec![(head.join("  "), String::new())];
    for row in body {
        let fields: Vec<String> = serde_json::from_value(row.clone())?;
        ensure!(
            fields.len() == head.len()
                && fields.iter().take(5).all(|field| !field.trim().is_empty()),
            "Invalid Yarn outdated row"
        );
        rows.push((fields.join("  "), String::new()));
    }
    Ok(rows)
}
