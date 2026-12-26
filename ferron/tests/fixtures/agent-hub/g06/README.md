# Linux IPC 1.7 · G06

Call Client::hello_g06(). On downgrade use only the negotiated API. Look for each independent capability acp, handoff, templates. Request explicit actions in order tasks.read, tasks.write, optional messages, interactions, git.prepare, review, acp, handoff, templates. Bind and subscribe before use. Review and Git retain their existing rights. Unknown capabilities grant nothing.

## ACP v1

Run the same verified executable with --acp and the same profile environment. Use JSONL over stdio. One session per adapter. Use a workspace card created via SelectedCreate. Pass the grant binding only through stdin. Use an empty mcpServers array. A session is scoped to the physical project and task. On reconnect use the current authorized binding for that project. Never substitute a task from another root. Record sessionId and operation_id before disconnecting. session/load observes the existing attempt without launching. A repeated prompt UUID must have identical text. EOF disconnects. session/cancel addresses the observed attempt. Require acp, read/write and interactions. Disable in the IDE when AI is off.

Plain text only. _meta.hub.kind=plan in session/request_permission is local launch consent. Tool decisions have kind=tool, request_id and deadline shared with approvals.list. Return outcome {outcome:"selected",optionId:"allow_once"} or reject_once. A decision in the panel supersedes an outstanding prompt. Do not copy binding IDs into history. Unknown or revoked scope fails closed.

## Handoff

Use hub_protocol::g06::Preview then Assign::new or SecondOpinion::new with the exact returned Plan and a fresh UUID. Only enable the actions actually offered. Summary and selected runs are explicit. Omitted material is not requested. An unavailable agent or limit requires another explicit choice. An assignment keeps the task. Second opinion returns a separate related task. Never infer a run from a revision. After a rules change refresh rules and get a new preview. Restore accepted commands with operations.get and check the returned operation and task. Do not retry unknown outcomes blindly.

## Templates

Use g06::{List,TemplatePreview,Save,Delete}. Catalog.items includes tombstones (template=null). Builtins are immutable suggestions. Save a copy under a new ID at revision "0". Update and delete with the exact per-ID revision. Deletion increments the counter. Only an explicit recreation using that tombstone revision can reuse its ID. On stale_revision keep the draft, refresh and compare. Replay the identical Save/Delete UUID and body to recover a lost reply. Commands are never supplied by a template. A verification request uses only the approved project command. Preview does not create, prepare, queue or execute.

## Reconciliation

Use tasks.read and tasks.write with the corresponding grant. approvals.list additionally requires interactions. Workspace cards offer acp for chat. Read prompt and git_mode before first launch with agents.select. After a step check tasks.assign and tasks.second_opinion independently. A new agent requires fresh launch consent. An assignment advances the original revision by exactly one. A second opinion creates a planned card at revision "1" with task.opinion_of equal to the original task ID. Neither receipt has an active run. Rebind the same physical project, subscribe and use Client::recover_assign or Client::recover_second_opinion with the current project ID and original operation UUID. Confirm the relation with tasks.get on the new card. A different body under the same UUID gives operation_conflict. An unknown outcome is not permission to repeat. A changed policy invalidates the plan, obtain new rules and consent.

Tool deadlines are opaque strings copied verbatim from approvals.list. The panel and adapter race on the same request_id. Close the pending UI on tool_call_update with status completed even when the response came from the panel. Ignore a late response. Only the local plan includes execution and prompt. The configured provider manages tool approval and may access the network.

## Linux pair

Run `TMPDIR=/tmp python3 -I -B -u scripts/ferron-working.py ./agent-hub workspace/g06` with Xvfb, xdotool, bubblewrap, Git and Python 3 on PATH. The ordinary owner and Desktop use disposable HOME and XDG directories. A separate Python panel obtains Desktop approval. Qwen and OpenCode are local synthetic executables. The panel waits for the first text segment before responding. After EOF a new process loads the session and sees the same pending ID and deadline. Cancel addresses only the observed run. When the original prompt RPC is still open it ends with stopReason cancelled. A rejected tool is a response, not cancellation of the turn.

For assignment, load the same session and submit a new text instruction with a new UUID. The new launch plan contains the selected input and that instruction. Do not send history again. For an opinion, open the new task_id via session/new, use tasks.get.prompt verbatim on the first turn and confirm the new plan. Check git_mode workspace and the acp action, execution.workspace temporary, source_writable false, checks empty. The owner hides the source directory in bubblewrap and uses a separate writable temporary directory. The linked card does not accept ordinary launches. Without acp and interactions the handoff itself remains available, chat execution requires a separate grant.

A template's verification flag requires an approved check when true. A false value never disables the project's command. Show execution.checks as the effective list. The template's reviewer is a requested choice for a later explicit review. No automatic review. A policy unsupported by SelectedCreate, including isolate_new_tasks, blocks preview and save. Store per physical project under the owner's data directory (templates-v1). No import of the experimental shared HOME directory.

Before testing on disposable data take a copy of the stopped profile. New handoffs add a transfer object on the affected task only. The strict 1.6 book reader rejects those records. Restore the pre-test profile with the old binary for rollback and keep the new profile separately. Do not remove transfer from an opinion or reuse the resulting task in the original directory.

For a live ACP turn both card projections advertise `acp.resume` instead of
`acp`. Use session/load with the saved sessionId and current binding.
Optional _meta.hub.run_token, operation_id and run must match the live attempt.
session/new cannot take over an active turn. After load, a terminal session/update
(agent_thought_chunk with end_turn or cancelled) carries the same run and
run_token=null even without new answer text. Clear stop controls on this frame.

Execution.mode and execution.effort are nullable effective wire strings. Show them
with model, CLI and checks before consent. A transfer keeps the selected input
and the subsequent turns up to the next assignment. The new boundary prior_runs
is stored with the transfer. Legacy transfers without that boundary only supply
the selected input. At 32 attempts, acp and tasks.assign are unavailable
(limit_exceeded). A supported second opinion has its own attempt budget.
Back up profile data while stopped. Restore the separate pre-G06 copy for a
downgrade, keeping the newer book and template data separately.

### Offering another agent

On subscribed 1.7 connections with write and handoff, refresh agents.list after
a turn. Match tasks.get.backend to an entry such as
`{"backend":"codex","state":"unavailable","authorization":"unknown","reason":"quota_exhausted"}`.
This advisory is based only on the local Codex app-server's structured primary
window at exactly 100% with a future reset. It lasts at most 60 seconds,
ending sooner on reset, replacement update or owner restart. Other backends
and missing evidence do not imply a known remaining balance. Neither a text
message nor a Hub size/attempt limit counts. Only offer available alternatives
when tasks.assign is advertised. Require handoff.preview, user choice and
confirmation as usual. Never switch or start automatically.
