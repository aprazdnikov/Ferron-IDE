#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    use agent_hub::client::git_preview::Stand;
    use anyhow::Context;
    use hub_protocol::{Counter, OperationId, git::Mode};
    let mut args = std::env::args().skip(1);
    let home = std::path::PathBuf::from(args.next().context("Missing fixture")?);
    let access = OperationId(args.next().context("Missing access UUID")?.parse()?);
    let operation = OperationId(args.next().context("Missing preparation UUID")?.parse()?);
    anyhow::ensure!(access != operation, "Separate UUIDs required");
    let task = args.next().context("Missing task")?;
    let rules = Counter(args.next().context("Missing rules revision")?.parse()?);
    let branch = args.next().context("Missing proposed branch")?;
    let mut stand = Stand::request(&home, access, || println!("pending"))?;
    let review = stand.preview(task, rules, branch)?;
    let mut display = serde_json::to_value(review.plan())?;
    display["excluded"] = serde_json::json!(match review.plan().mode {
        Mode::Shared =>
            "IDE buffers excluded. May change the main branch, index and files. Shared preparation disabled.",
        Mode::Isolated =>
            "IDE buffers, local changes, index changes and untracked files excluded. Creates a linked worktree.",
    });
    if !review.can_prepare() {
        display["allowed_actions"] = serde_json::json!([]);
        println!("{display}");
        return Ok(());
    }
    println!("{display}");
    let mut consent = String::new();
    std::io::stdin().read_line(&mut consent)?;
    if consent.trim() == "revoke" {
        stand.revoke(operation)?;
        anyhow::ensure!(
            stand
                .preview(
                    review.plan().task_id.clone(),
                    rules,
                    review.plan().branch.clone()
                )
                .is_err(),
            "Preview after revoke"
        );
        println!("revoked");
    } else if consent.trim() == "prepare" {
        let request = stand.confirm(review, operation)?;
        if let Some(missing) = args.next() {
            stand.verify_missing(OperationId(missing.parse()?))?;
        }
        let outcome = match stand.reconcile(&request) {
            Ok(outcome) => outcome,
            Err(error) if error.is::<std::io::Error>() => {
                println!("disconnected");
                consent.clear();
                std::io::stdin().read_line(&mut consent)?;
                anyhow::ensure!(consent.trim() == "reconnect", "Recovery cancelled");
                let request = stand.reauthorize(
                    &home,
                    &request,
                    OperationId(uuid::Uuid::new_v4()),
                    || println!("pending"),
                )?;
                stand.reconcile(&request)?
            }
            Err(error) => return Err(error),
        };
        println!("{}", serde_json::to_string(&outcome)?);
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {}
