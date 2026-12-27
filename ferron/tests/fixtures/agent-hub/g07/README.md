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
For explicit routing, changes[].backend is the saved implementer of the
corresponding step, including after transfer or restart. Without routing it
is shown only once every step has a report and all implementers agree.
Otherwise the string is "unknown". This identifies execution, never the
author of a line. The draft backend is not evidence.
A stale selection revision returns stale_revision even after restart.
A matching confirmation consumes its ticket even on HEAD drift. Restoring
the previous SHA requires a fresh preview. Manual work uses prepared copies
without dynamic tools. Only agent selection offers task_repositories.

Read Catalog.rules_revision and Catalog.revision (present with task_id)
for repositories.preview independently of teams. Card offers teams.plan
and repositories.list by grant, tasks.stop while live. Use Office for
desktop.open, Plan for teams.start, teams.resume, teams.handoff and
tasks.stop, Catalog for tasks.set_repositories. A confirmation additionally
requires the corresponding action in Preview.

For planner-generated starts send steps=[] and expect an empty plan.
For explicit starts verify the exact ordered steps. For resume and
handoff send steps=[] and display the stored steps from the response.
Team previews list the chosen group first, then the other two floors.
Show roles including cli, backend, model, mode, effort and availability,
limitations, checks and repository root/base_sha before consent. Null
values are unknown. Handoff receipts have active=null even during work.
They record only a scheduling change. Refresh Plan for the live token.

Both teams.plan and teams.preview require a known transfer target. Before
the plan exists only transfer=null (cancel) or steps=null (remaining work)
is valid. Explicit indices must form a nonempty, duplicate-free subset
of the plan. At preview and confirmation exclude claimed and completed
steps individually, even when parallel work finishes out of order.

Plan.dispatch is the active mode. Plan.dispatches lists choices for a
new launch. Never infer one from the other. For live changes use
Plan::handoff_preview(Some(Transfer { target: "south".into(), steps:
Some(vec![1]) })) or handoff_preview(None) for cancellation. Only
Progress.state="pending" denotes an unclaimed step. Refresh on each
change. Older replies without dispatch remain readable.

On Linux use a workspace draft under the non-Git parent. Save mode
"agent" with allowed items, preview a manual team with steps=[] and
confirm. Configure the implementer as Codex for a dynamicTools test.
In a fresh thread/start check dynamicTools for task_repositories.
Send item/tool/call with params {"tool":"task_repositories","arguments":
{"action":"list"}}. Use the exact returned relative name as repository
in {"action":"attach","repository":"api"}. Check result.success and
contentItems before writing. Use files or read for branch-free access.

Plan.resume_steps is optional on the wire and defaults to []. Require
teams.resume in allowed_actions. The first choice is next_step, the
first unfinished index. Preserve completed steps beyond a gap on this
default path. With no saved plan, [0] restarts planning. With two
accepted steps [2,1,0] starts at checking and review by default (2).
For an earlier choice explicitly warn before consent that work from
the selected index will be repeated on current files without rollback.
Use Plan::resume_preview(index), display the returned preview including
limitations, then require separate confirmation. A live transfer uses
the current job's own floor without treating it as another job.

Repository checks belong to the current attempt only. At the durable start
of a continuation the previous checks are cleared together. A cancelled
check has no verdict. Exit code zero means passed, other exit codes mean
failed. On failure the remaining copies have no verdict and review does
not start. Resuming at the check boundary preserves step reports and runs
checks again in all attached copies before review.

Optional repositories.list result observed_at_ms is a decimal string in Unix
milliseconds from the owner's clock after collection. Subtract each change's
observed_at on that clock, then add elapsed monotonic time. Missing, reversed
or zero timestamps cannot establish freshness. Repeating an observation must
not reset its age. Discard markers on disconnect or revocation.
