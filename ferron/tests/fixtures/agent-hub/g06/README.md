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
