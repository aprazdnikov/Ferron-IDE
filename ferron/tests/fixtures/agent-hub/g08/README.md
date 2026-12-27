# GitLab automation · IPC 1.9

Use hello_g08(), explicit consent, resolve and subscribe, then client.call(hub_protocol::g08::List { project_id }). All calls require tasks.read and automation.read. Stop and CreateTask also require tasks.write. Publish requires automation.publish. Request only supported capabilities. A 1.0–1.8 response disables this extension.

List is local. Get checks the remote version. Show unverified or stale jobs separately. Match canonical root, host including port, repository, event_id and version. MR version is base_sha:start_sha:head_sha. Pipeline version is sha:updated_at. Only offer allowed_actions. Job statuses are pending, queued, running, review, publishing, done, skipped, cancelled, stale and failed. Policy local forbids publication. Author is the decimal GitLab /user ID for the configured connection. Show it before explicit confirmation.

Publish a nonempty selection by zero-based index with the exact position and edited body. Lines start at one, old_line refers to old_path, new_line to new_path. No position means a general comment. The receipt confirms admission only. Poll Get. Show published links independently of failed items. An uncertain item permits reconciliation only. Retry the original request with the original operation_id after reconnecting and subscribing, updating only project_id. The immutable receipt does not imply a second POST. A definite failure permits a new UUID only with a fresh verified Get and explicit consent for unsent items. Never retry unknown outcomes with a new UUID. Handle access_denied, wrong_project, stale_revision, stale_result, unsupported, operation_conflict, outcome_unknown, busy, limit_exceeded and unavailable.

CreateTask returns an editable local draft from allowlisted failed pipeline metadata. Discarding it has no task effect. Explicit save uses tasks.create separately. Neither draft nor stop authorizes a launch.

IPC 1.9 optional capability automation.pages adds automation.page with the same
subscription and rights as automation.list. Start at offset 0 with snapshot null.
Pass back the exact next_offset and snapshot until next_offset is null. Offsets
count visible jobs. A changed visible catalog returns stale_result. Discard all
pages and restart explicitly. No snapshot grants access. The old method fails
with limit_exceeded if the complete response cannot fit. Pages contain at most
64 jobs and 960 KiB of JSON. A single oversized job fails explicitly.
Client::automation_catalog(&List) falls back to automation.list only when the
capability is absent. It accepts at most 256 pages and 16 MiB of serialized
responses in aggregate and rejects inconsistent snapshots and repeated job IDs.

Independent IPC 1.9 extensions are in extensions.json and extensions.jsonl.
Generate the schema with cargo run --locked -p hub-protocol --example extensions.
Validate the request, reply and failure pairs with cargo test -p hub-protocol --test g08.
A session grant expires on disconnect. Template lookup never replays a mutation.

For local IPC 1.9 compare the complete g08::local_profile(&welcome) before
restoring any binding. A missing, ambiguous or different value requires new
consent. This is an opaque profile identifier, not authentication. SSH keeps
remote.profile and host verification. Persist neither credentials nor drafts.

With automation.receipt and automation.read, subscribe and use Client::call
with g08::ReceiptQuery { project_id, job_id, operation_id, action }. Require
tasks.read and the original action grant in extensions.json. Match version
against the original event. A missing or foreign receipt is outcome_unknown.
The query reads only the local book. It never schedules a retry or calls GitLab.
An accepted publish is not delivery. Read automation.get and check version,
selected indices and links. Uncertain delivery requires manual reconciliation.
