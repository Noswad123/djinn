# Native read-only worker capsule

ARC-0022 continuation: Linux single-host **owned foreground execution** with one
explicit OpenAI-compatible chat-completion transport. This is implemented source
and controlled-loopback validation, **not independent acceptance, installed/native
qualification, real-provider qualification or permission to dispatch**. The first
partial handoff remains historical; this continuation does not change shared v1.

## Public CLI

```text
djinn worker capabilities
djinn worker reserve --store ABS --request ABS --consent ABS
djinn worker admit   --store ABS --request ABS --consent ABS --provider-file ABS
djinn worker cancel  --store ABS --request ABS --consent ABS
djinn worker lookup  --store ABS --request ABS
djinn worker inspect --store ABS --request ABS
djinn worker result  --store ABS --request ABS
```

All request/selector bodies use the unchanged closed `coven-djinn-pilot.v1` catalog.
JSON is the default output. Paths must be absolute, lexical UTF-8 paths with
no-follow traversal. Request files are bounded single-link regular files; consent/
provider documents additionally require effective-UID ownership and no group/other
permissions (normally 0600). No stdin, config/profile/role, ambient auth, UI,
`session run`, broad registry, resume, saved grant or provider fallback is consulted.

First reserve creates a new 0700 store leaf under an existing parent. **Only
reserve creates stores.** Missing-store admit/cancel leave the path absent.
An existing directory missing authority remains unknown, never re-bootstrapped.
Mutators wait at most three seconds for concurrent initial publication. A crash
before first publication can strand an empty directory: reconcile explicitly,
never delete uncertainty or invent a fresh attempt as a workaround.

Admission runs in the foreground: after committing the immutable admitted receipt,
it claims and supervises at most one owned loop, and normally returns the original
receipt after the execution wait. Another invocation may lookup/inspect/cancel
while it is running. Exit 0/admitted proves admission, **not** result success or
acceptance. A failed local execution can have the same frozen admitted receipt.

Omitting `--provider-file` never starts effects. It returns a historical receipt on
same-key replay; a fresh admission without a supported explicit provider freezes
`provider_driver_unsupported`. A replay with provider input may claim only a
not-yet-started admission, after fresh exact consent. A durable start intent is
never re-started, even if no worker was actually spawned before a crash.

Exit 0 means known success/found; 1 invalid/conflict/frozen rejection; 2 unknown,
not-found/not-available/durability-unconfirmed. Responses are capped at 1 MiB plus
newline. Malformed/unkeyable/local errors are closed local objects, not fabricated
shared receipts:

```json
{"schema":"djinn.worker-error.v1","contract":"coven-djinn-pilot.v1","outcome":"unknown","reason":"local_stop_unconfirmed"}
```

`outcome` is `unknown` or `invalid_request`; reasons are static bounded codes, never
raw filesystem/provider errors, credentials or error bodies. A post-admission
execution/refusal error does not overwrite the admitted receipt: reconcile by its
original operation key. Capabilities is static (`djinn.worker-capabilities.v1`),
reports `owned_foreground_process` and only `openai-compatible-chat.v1`, with native
qualification, live status, remote quiescence and semantic acceptance unestablished.
Capabilities and all read commands do no provider/config/auth initialization or
application writes/repair; result emits verified seal metadata, not private bodies.

### Opt-in sealed result chunks (ARC-0021 prerequisite)

```text
djinn worker result-read --store ABS --request ABS --trust-local-controller
```

This distinct extension uses `djinn.worker-result-read.v1`. Existing pilot `result`
metadata and `djinn.worker-capabilities.v1` fields/command list are **unchanged**;
this prerequisite does not advertise controller support or native qualification.
The explicit flag is checked before request/authority/artifact opens. Without it,
return `invalid_request/unauthorized` with no body. It expresses a cooperating local
controller invocation, **not same-UID authentication**, a worker JSON grant or an
authorization to start/retry work. Ordinary CLI argument-parser errors stay ordinary
CLI errors. No consent/provider/configuration documents are opened by this command.

Closed selector (every field required):
`{contract,caller,reservation_ref,seal_ref,artifact_ref,offset,max_bytes}`.
Caller and Refs retain pilot shapes. `seal_ref` is the original structured seal Ref;
`artifact_ref` is exactly the selected seal's result `{id,sha256}` (raw byte digest),
never a path, transcript Ref or arbitrary artifact selector. Offset is a safe uint
in 0..1048576, max_bytes in 1..16384; duplicate/extra fields, unsafe scalar spellings
and unknown versions reject. Input is at most 1 MiB via the existing no-follow
single-link regular-file request reader.

Closed response: `{contract,selector,outcome,total_bytes,bytes,next_offset,complete}`.
Outcomes are `available`, `not_available`, `not_found`. All four data fields are null
unless available. Available bytes are a uint8 octet array, not UTF-8 or private
artifact envelopes. Return at most max_bytes, next_offset=offset+length, complete iff
next_offset=total_bytes; an empty chunk is allowed only at EOF (including empty
results). Offset beyond a known result's size rejects as selector_mismatch. Check
the complete canonical encoded response **including selector and trailing newline**
against 128 KiB; exhaustion returns read_limit, never truncation. Controller consumers
must reassemble/check the full raw result count and SHA256 themselves.

Before exposing bytes, reuse the native authority's full integrity validation:
Caller/reservation, admission B/P/context/inputs/native identities, exact full seal
Ref, observed local termination, raw result count/digest and private artifact
execution/Owner binding. Existing transcript integrity/event-range validation still
runs internally; **no transcript, Owner/hash, private control document or other
metadata is exported**. Same-content foreign IDs/envelopes are not ownership.

Closed error: `{contract,outcome,reason}`, outcome `invalid_request` or `unknown`;
reason is only `schema_invalid`, `unauthorized`, `selector_mismatch`,
`authority_unavailable`, `artifact_corrupt`, `read_limit`, `read_deadline`.
Missing/corrupt/unreadable authority is unknown, not fabricated absence. not_found
requires a valid authority proving an absent Caller/target; a known foreign binding
refuses. not_available means the exact selected reservation has no sealed result.
Exit 0 means available, 1 invalid/unauthorized/mismatched request, 2 unknown or
not_found/not_available. Errors never include partial result bodies or raw I/O errors.

Reads do not create stores/locks, mutate/repair authority, adopt orphans, start/claim
execution, resolve user state or initialize providers. Three-second cooperative
deadline checks surround request processing/integrity verification/encoding, and
existing bounded readers perform their own checks. They do **not** promise hard
preemption of arbitrary kernel/storage I/O or an atomic adversarial-host snapshot.
Focused tests under `result_read/tests.rs` use owned synthetic stores/results only;
CLI coverage also reuses the existing controlled loopback producer, never a real
provider. Full controller/native-import facade/receiver integration remains gated.

## Explicit local operator documents

Consent is closed/versioned local CLI data, not a new shared-wire message:

```text
{
  schema: "djinn.worker-local-consent.v1",
  authorization_id: id, authority_id: id, workspace_id: id, epoch: id,
  caller: {authority_id:id, run_id:id, assignment_id:id, attempt_id:id},
  valid_from_unix_ms: uint, expires_unix_ms: uint, revoked: bool,
  admission: null | {
    assignment_revision:uint, context_sha256:digest, inputs_sha256:digest,
    policy_sha256:digest,
    provider:{provider_id:id, model_id:id, credential_ref:ExactRef|null}
  }
}
```

All fields are required, unknown keys reject. Use narrow current validity. At
admission `authorization_ref.id` equals `authorization_id` and its SHA256 is the
ordinary SHA256 of the exact consent file bytes, including whitespace/newlines.
The authority freezes exact authority/workspace/epoch identity, not its pathname.

Pre-lock caller checks are only early denial. Mutators resolve current consent
again after lock acquisition and before commit. Claim resolves a fresh current
document **under the writer lock**, checks the full admitted request's Caller,
revision, context/input/P/provider bindings, validity and revocation, and only then
publishes start intent. Historical receipt replay is never execution permission.
Caller-valid but admission-denied consent cannot start a producer. Claim reads one
document snapshot for both exact consent and workspace/epoch binding.

`--provider-file` is admit-only. Its closed local schema is:

```text
{
  schema: "djinn.worker-provider.v1",
  mode: "openai-compatible-chat.v1",
  provider_id: id, model_id: id, credential_id: id,
  endpoint: string, bearer_token: string, allow_loopback_http: bool
}
```

Provider/model IDs must exactly match the request. For this transport,
`credential_ref` must be nonnull, its ID equals `credential_id`, and its SHA256 is
ordinary SHA256 of the **exact provider file bytes**. Thus endpoint, mode and
credential are bound through the frozen provider and exact consent; changing any
of them is not an ambient reload. Provider bytes are checked again after claim.
Store/provider/consent input paths cannot be selected as source files. There is no
credential vault, OAuth, environment token, user config, installed session or
provider discovery fallback. Keep the explicit documents outside source roots.

Endpoints must be HTTPS, without userinfo/query/fragment. HTTP is allowed only with
explicit `allow_loopback_http:true` and a numeric loopback IP, for cooperating local
endpoints/controlled tests; no HTTP hostname/DNS alias exception exists. Endpoint
length is capped at 2048 bytes. Bearer tokens are bounded 8..4096-byte ASCII token
characters, with no whitespace/control/header injection. Neither document content
nor credentials are written to authority/transcripts or passed in argv/environment.
Exact credential echoes in decoded response/arguments/tool output are refused
before output/transcript publication. Provider error bodies are never retained.

This is an explicit **trusted cooperating local operator/controller** boundary,
not signed remote auth or malicious same-UID protection. The operator must supply
the existing workspace/epoch and current control-plane consent; ticket readiness,
graph/preparation approval and UI roles supply no grant. Changed/revoked consent
denies future mutations/claims; it is not an implicit in-flight cancellation.
Use an explicitly authorized cancel operation for an admitted/running attempt.

## Production loop, transport and local proof

The parent commits admission and then durable start intent under a persistent
flock. Claim mints a private execution Owner capability; only its hash persists.
Reads, receipts, PIDs and restart discovery cannot reconstruct it. Capacity stays
held while start/termination is uncertain.

Continuation 03 adds a pure unstarted snapshot and exact encoded IPC feasibility
check **before** claim. Private input IPC is capped at **4 MiB**, accommodating a
legal 1-MiB raw provider document expanded as a JSON string plus admitted payload/
native bindings. Provider whitespace/escapes and exact refs are preserved, not
silently canonicalized. This is not a change to the shared 1-MiB request/coordination
limit, 64-KiB context or the separate 2-MiB outgoing HTTP body ceiling. A failed
deterministic preflight does not publish start intent; uncertainty is never cleared
or auto-restarted as recovery.

The parent launches only the current native executable's hidden implementation
verb over its own Unix socket. The child verifies parent socket credentials, gets
an empty environment, a separate process group and a parent-death SIGKILL binding.
The bounded private IPC carries exact admitted input/source bindings and explicit
provider bytes, never a worker-selected output path. The child runs the capsule's
own fresh registry and loop, not ordinary `complete_with_tools` or agent sessions.

A retained cancel ACK observed at claim prevents spawning/dispatch; the owner can
finalize the admitted but unstarted cancellation without a seal. For the later
claim-to-dispatch race, a child cannot run until its full input ends at EOF. Final
EOF release is checked/serialized against cancel commits under the authority
writer lock (and rechecks the deadline). Thus a committed pre-dispatch ACK withholds
runnable input and the nonrunnable child is stopped/reaped before terminal proof.
Dispatch release is the ordering boundary: an ACK after release requests stopping
already-authorized work, not proof that remote computation never began. Input and
output use the private duplex stdin socket; stdout is null, never evidence.

The dedicated native HTTP method (`djinn-agent::worker_capsule_http_once`) performs
one exchange: no proxy inheritance, redirects, HTTP/transport retries, HTTP/2,
credential discovery or remote-hosted tool activation. Outgoing JSON is <=2 MiB;
response bytes <=8 MiB, checked both at Content-Length and on each chunk. Connect
timeout is 5 seconds; per-call and overall attempt deadlines never exceed 60
seconds. Responses must have one choice, a supported assistant message and either
a completed text result or **exactly one** function call. Parallel calls are
disabled in requests and whole multi-tool responses are refused, never partially
executed. At most eight tools can run (at most nine HTTP exchanges including final
completion). Raw argument strings survive until strict duplicate-free/depth/
integer/schema validation; floats/exponents and unsupported response shapes fail
closed rather than being normalized or partially consumed.

The supervisor polls durable cancellation and owns the Child handle. A cancel
command commits only an immutable ACK. On cancel/deadline the owner signals its
own loop group and waits/reaps before recording local termination. Normal successful
exit plus an exact attempt-bound output frame wins a concurrent cancel ACK.
Result/transcript bytes are sealed **only after actual child exit/reap**, covering
local transport/runtime threads. Remote provider computation is not claimed stopped.

The owner caches the **actual exit status**, including a normal exit discovered
while stopping. After successful normal reap it re-drains to bounded EOF and
validates the exact complete frame before choosing terminal facts; an earlier
read's WouldBlock/EOF observation cannot relabel completion as cancel/deadline.
Signal/nonzero exit never promotes a buffered complete frame to completion.

Forced cancellation/deadline has no complete transcript: it records observed local
termination with the actual cause and **no seal**, never invented/truncated evidence.
If a blocked kernel operation cannot be proved stopped within the bounded join
wait, return `unknown/local_stop_unconfirmed`, hold ownership/capacity, and never
publish observed termination/result availability. This is not universal kernel
preemption. Parent crash/start ambiguity never authorizes an automatic restart.

## Authority, narrow tools and artifacts

An atomic checksummed `authority.json` snapshot commits native session/task/capacity
records and frozen keyed receipts together: file sync, rename, directory sync.
Capsule `wss_`/`wtk_` identities resolve to these real durable records; they are not
legacy `agt_`, UI `ses_`, panes/PIDs, folder spawn reports or mutable summaries.
Any legacy engine binding is separate and nullable; this transport does not pretend
to create a legacy agent-engine session. R is not B. Same bytes replay; altered
binding/new request ID conflicts without overwriting the receipt. Valid rejections
remain frozen. One `local-readonly` capacity unit is enforced per private store;
store bounds are 64 attempts, 192 decisions and 32 MiB, not a host-global scheduler.

Native device/inode **local-store** values use canonical decimal strings over the
full u64 range. Shared-wire safe-uint rules remain unchanged. Exact serialized
snapshots must pass the strict reload parser and invariants before publication.

`Registry` has exactly the frozen sorted subset of `read_file`/`search_files`;
empty means none. No shell/write/child/general networking/escalation/inherited grant
or runtime config/resume input exists. Closed invocation shapes are:

```text
read_file {root_index:uint,path:safe-relative-string} -> {utf8:string}
search_files {literal:nonempty-string-at-most-4096-bytes} ->
  {matches:[{root_index:uint,path:string,line:1-based-uint,utf8:string}]}
```

Literal search visits selected manifest files only, not a filesystem walker.
Actual reads re-open no-follow anchored roots and verify frozen root/file identity,
single-link regular files and exact selected source-byte hashes before exposing
bytes. Traversal/aliases/unselected files, root/source drift, known secret path
guards and private-store overlap are refused. Shared context/file/byte/output/
round ceilings are enforced without truncation. Custom auth/session trees must
also be excluded by the trusted operator; this is not a secret-content classifier
or hostile-filesystem/same-UID sandbox.

Artifacts use runtime-derived execution IDs and filenames. Private local envelopes
bind exact artifact ID, execution and Owner hash as well as payload count/digest;
shared seals hash only the exact raw result/transcript payload bytes. Matching
foreign content is not ownership. Only a still-held Owner may retry seal publication
after a transient failure, using exact matching complete envelopes and re-syncing
existing files. There is no provider restart, orphan scan/adoption or arbitrary
worker path. Reads verify seal refs, exact I/B/P/context/input/native bindings and
artifact bytes/event ranges; semantic acceptance remains unestablished.

## Focused controlled validation

From the repository root:

```sh
DJINN_CAPSULE_LINT=1 bash crates/djinn-cli/src/worker_capsule/validate.sh
```

Offline locked Cargo, two jobs, installed caches, system OpenSSL, scoped TMPDIR/
CARGO_TARGET_DIR in one verified disk-backed run. EXIT/INT/TERM cleanup stops/reaps
owned test groups before deleting only the exact run. Failed/debugging iterations
may explicitly retain the stopped target (`DJINN_CAPSULE_RETAIN_TARGET=1`) and reuse
its marked exact path (`DJINN_CAPSULE_OWNED_RUN=...`); final validation without the
retain flag removes it. `DJINN_CAPSULE_LINT_ONLY=1` reuses the same setup for lint
only. Do not point these flags at another session's artifacts.

The module (including its tests), new CLI tests and narrow native transport method
deny warnings and `clippy::all`; unrelated baseline lint warnings are not suppressed
or rewritten. The final controlled suite is 45 module tests plus 12 CLI tests,
including actual owned child stop/reap and the 60-second deadline. Loopback servers,
credentials, sources and consent are synthetic fixtures, never real-provider
qualification. Common fixture SHA256 remains
`e009ffd209bdeebe6111f47e16f0e18903d8a582c448fd3c93b54ee9cac80e7e`.

New supervisor-boundary tests use private injected scheduling checkpoints, gated
owned HTTP producers and `waitid(WNOWAIT)` child-event barriers (not read-side PID
recovery). They force cancel-before-claim, cancel-before-EOF, both reviewed normal-
exit read/wait/stop races with cancel and expired deadline, nonzero/killed frames,
and near-limit provider raw JSON/context/ref/consent cases. Three of the module
test entries are child-harness entry points, not independent semantic proofs. No
production environment/CLI scheduling or executable override is exposed. An actual
parent-kill/PDEATHSIG regression remains explicitly unperformed/unqualified; owned
child kill/reap tests do not establish that separate guarantee.

Unsupported/unqualified: other provider modes, streaming/multiple-choice/parallel
tool response shapes, ambient auth/OAuth, detached supervisor/service, automatic
restart/reclaim/genesis repair, malicious same-UID/hostile filesystem protection,
universal kernel/control-plane filesystem preemption, remote quiescence, power-cut
durability, installed/real-provider/native ARC-0021 qualification, Coven dispatch/
interoperability, monitor and semantic acceptance. Initial local-store format
changes fail closed on incompatible disposable pilot stores; no automatic migration
or reinterpretation of old uncertain execution ownership is performed.
