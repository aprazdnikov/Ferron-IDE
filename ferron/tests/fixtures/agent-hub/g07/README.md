# Linux IPC 1.8 · office and repository selection

Use Client::hello_g07 and Client::call with hub_protocol::g07. Require exact
negotiation and individual capabilities. Request tasks.read, tasks.write,
interactions (for questions), git.prepare (for workspace operations), then
teams and/or repositories in this order. Earlier rights never imply these.
Subscribe to the physical parent after every bind. Re-read teams.plan and
repositories.list on events, and poll while a turn is active.

Teams, PlanQuery and Repositories are subscribed reads. Open accepts only
target "office" and needs write. On a parent without Git use SelectedCreate
without git_mode, then RepositoryPreview, SetRepositories::new. Use the
catalog IDs only, bound to the physical parent and repository across binds.
Manual attaches writable items. Agent grants the MCP task_repositories tool
an allowlist. Read-only items never receive branches.

Use TeamPreview then Start, Resume or Handoff::new with the exact query,
typed preview and fresh UUID. Require the action in allowed_actions. Keep
the original body for retries. After loss call OperationGet and Method::check
on the original command with the current project binding. Changed bodies
produce operation_conflict. Never replay outcome_unknown blindly. Conflicts
during execution retain copies and appear in the plan result. Stop through
tasks.stop with current revision and exact run_token.

Dispatch is manual, sequential or parallel. Group names north, south, lobby.
All step indices and depends_on are zero based. For parallel across child
repositories supply two independent steps on separate writable manual
items and different specialist floors. For dynamic selection no parallel.
Resume at next_step with steps=[] using the saved plan. A live handoff
uses transfer.target and transfer.steps (null for all remaining steps).
Cancel with transfer=null. Activation always requires fresh consent.
Only Desktop can configure the alpha and role executables.

For path indicators poll every five seconds by task_id. Keys are project,
repository_id, worktree and relative path. source git means observed Git
changes, not proof of authorship. observed_at is Unix milliseconds as a
decimal string. Clear after 15 seconds, disconnect, revoke or project change.
Empty changes are conclusive only with complete=true.
