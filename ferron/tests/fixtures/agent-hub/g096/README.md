# Optional IPC 1.9 extensions

Require subscription and tasks.read and tasks.write. For messages also require messages.
Select a task with its own tasks.get.prepared checkout and tasks.preview action.
Require git.prepare for that checkout. Never pass a path from another task.
With context.profile, include rule_profile in a configured start or enqueue preview,
for example {"name":"Tests","text":"Check the existing regression tests."}.
The name is trimmed, free of controls and 1–64 UTF-8 bytes. Text is nonblank,
NUL-free and up to 4096 bytes. Omitting the object preserves project rules alone.

With context.followup use the last run number (0 before the first queue dispatch).
A resume or new message needs instructions. A retry may replace instructions.
Queue and message resume use stored text. Only workspace cards advertising the
requested action qualify. Confirm using the original query plus operation_id,
preview_id, prompt_sha256 and snapshot_sha256 from the typed builder. Each message
waits for review before execution. On stale_revision, stale_run, stale_rules or
stale_result refresh the card and preview. After lost acknowledgements query
operations.get with the original operation_id. Never infer success from absence.

The tools/call example is MCP only. Require writable tools/list and user consent.
After a lost response compare memory_get including revision, sources and status.
Archive and concurrent changes require manual resolution.

## Local ACP history

Require local IPC 1.9 `acp.history` and ACP initialize result
`_meta.hub.history=true`. After fresh access approval, send `session/load`
with the saved sessionId, cwd, empty mcpServers and `_meta.hub` containing
the fresh binding_id, task_id and numeric run. Keep no binding or message
content in the recovery reference. The adapter checks the current profile,
physical project, task, latest ACP attempt and backend. A different attempt
or assignment requires a fresh decision. Never send a prompt to recover.

On success the response precedes session/update. Check the returned sessionId,
task_id and run before displaying any text. The adapter sends one
user_message_chunk for the stored step, then the retained nonempty answer
as agent_message_chunk for a finished run (null run_token). A live run
continues the usual stream and outstanding permission. Missing or older turns
are not reconstructed. Loading without run retains legacy behaviour.
