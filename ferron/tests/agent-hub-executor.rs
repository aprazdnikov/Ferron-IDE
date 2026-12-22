#![allow(dead_code, unused_imports)]
// The fixture exposes its received prompts only within a cfg(test) crate.
include!("../src/lib.rs");

mod desktop {
    include!("desktop_entry.inc");
    pub(super) fn open() -> anyhow::Result<()> {
        isolated_window()
    }
}

fn main() -> anyhow::Result<()> {
    use sha2::{Digest, Sha256};
    anyhow::ensure!(std::path::Path::new("/.dockerenv").exists());
    anyhow::ensure!(std::env::var("AGENT_HUB_ISOLATED_PROFILE")? == "/tmp/isolated");
    match std::env::args().nth(1).as_deref() {
        Some("--service") => service::run_isolated("--service")?,
        Some("--stop-idle-service") => return service::run_isolated("--stop-idle-service"),
        None => return desktop::open(),
        _ => anyhow::bail!("unexpected fixture command"),
    }
    let inputs = local_execution::fixture::RECEIVED
        .lock()
        .map_err(|_| anyhow::anyhow!("fixture input lock failed"))?;
    let records = inputs
        .iter()
        .map(|(root, prompt)| {
            serde_json::json!({
                "root":root,
                "bytes":prompt.len(),
                "sha256":Sha256::digest(prompt.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect::<String>(),
            })
        })
        .collect::<Vec<_>>();
    std::fs::write("/tmp/fixture-input.json", serde_json::to_vec(&records)?)?;
    Ok(())
}
