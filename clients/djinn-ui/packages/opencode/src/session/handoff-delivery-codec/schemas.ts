import { byteLength, requireValue, scalar } from "./json"

export const N = "djinn.handoff-delivery.v1"
export const C = "coven.handoff-reporting-native.v1"
type Rule<T> = (value: unknown) => T
type Shape = Record<string, Rule<unknown>>
type Output<S extends Shape> = { -readonly [K in keyof S]: ReturnType<S[K]> }

function object<const S extends Shape>(shape: S): Rule<Output<S>> {
  return (value) => {
    requireValue(typeof value === "object" && value !== null && !Array.isArray(value), "object")
    const record = value as Record<string, unknown>
    const keys = Object.keys(shape)
    requireValue(
      Object.keys(record).length === keys.length && keys.every((key) => Object.hasOwn(record, key)),
      "closed_fields",
    )
    return Object.fromEntries(keys.map((key) => [key, shape[key](record[key])])) as Output<S>
  }
}
function text(max = 16384, nonempty = false): Rule<string> {
  return (value) => {
    requireValue(typeof value === "string", "text")
    requireValue(value.length <= max && byteLength(value) <= max && (!nonempty || value.length > 0), "text_limit")
    scalar(value)
    return value
  }
}
function matching(regex: RegExp, max = 128): Rule<string> {
  return (value) => {
    const result = text(max, true)(value)
    requireValue(regex.test(result), "string_profile")
    return result
  }
}
const id = matching(/^[!-~]+$/)
const uuid = matching(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/)
const digest = matching(/^[0-9a-f]{64}$/)
const native =
  (prefix: string): Rule<string> =>
  (value) => {
    const result = id(value)
    requireValue(result.startsWith(prefix) && result.length > prefix.length, "native_id")
    return result
  }
const ses = native("ses_")
const msg = native("msg_")
const prt = native("prt_")
const uint: Rule<number> = (value) => {
  requireValue(typeof value === "number" && Number.isSafeInteger(value) && value >= 0 && !Object.is(value, -0), "uint")
  return value
}
const positive: Rule<number> = (value) => {
  const result = uint(value)
  requireValue(result >= 1, "positive_uint")
  return result
}
const u64: Rule<string> = (value) => {
  const result = matching(/^(0|[1-9][0-9]*)$/, 20)(value)
  requireValue(result.length < 20 || result <= "18446744073709551615", "u64_limit")
  return result
}
const bool: Rule<boolean> = (value) => {
  requireValue(typeof value === "boolean", "boolean")
  return value
}
function literal<const T extends string | number | boolean | null>(expected: T): Rule<T> {
  return (value) => {
    requireValue(value === expected, "literal")
    return expected
  }
}
function enumeration<const T extends readonly string[]>(...values: T): Rule<T[number]> {
  return (value) => {
    requireValue(typeof value === "string" && values.includes(value), "enum")
    return value as T[number]
  }
}
const nullable =
  <T>(rule: Rule<T>): Rule<T | null> =>
  (value) =>
    value === null ? null : rule(value)
function list<T>(rule: Rule<T>, max = 256, exact?: number): Rule<T[]> {
  return (value) => {
    requireValue(
      Array.isArray(value) && value.length <= max && (exact === undefined || value.length === exact),
      "list_limit",
    )
    return value.map(rule)
  }
}
const plainText = text()
const bodyText = text(65536, true)
const reportText: Rule<string> = (value) => {
  const result = bodyText(value)
  requireValue(!/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/u.test(result), "report_controls")
  return result
}
const path: Rule<string> = (value) => {
  const result = text()(value)
  requireValue(result.startsWith("/") && !/[\x00-\x1f\x7f-\x9f]/u.test(result), "absolute_path")
  requireValue(
    result === "/" ||
      result
        .slice(1)
        .split("/")
        .every((p) => p !== "" && p !== "." && p !== ".."),
    "canonical_path",
  )
  return result
}
const socket: Rule<string> = (value) => {
  const result = path(value)
  requireValue(byteLength(result) <= 100, "socket_limit")
  return result
}
const endpoint: Rule<string> = (value) => {
  const result = text(2048, true)(value)
  requireValue(/^https:\/\//i.test(result) && !/[\s\x00-\x1f\x7f-\x9f?#]/u.test(result), "https_endpoint")
  let parsed: URL
  try {
    parsed = new URL(result)
  } catch {
    requireValue(false, "https_endpoint")
  }
  requireValue(
    parsed.protocol === "https:" &&
      parsed.host !== "" &&
      parsed.username === "" &&
      parsed.password === "" &&
      !result.slice(8).split("/")[0].includes("@"),
    "https_endpoint",
  )
  return result
}
const Ref = object({ id, sha256: digest })
const Caller = object({ authority_id: id, run_id: id, assignment_id: id, attempt_id: id })
const Sender = object({ controller_authority_id: id, run_id: id })
const Workspace = object({ workspace_id: matching(/^[0-9a-f]{32}$/), epoch_id: matching(/^[0-9a-f]{32}$/) })
const purpose = enumeration("contribute", "compose", "verify")
const SummaryPolicy = object({
  trigger: literal("each_material_change"),
  renderer: literal("actionable-v1"),
  max_report_bytes: literal(65536),
})
const Policy = object({
  kind: literal("report_only_v1"),
  tools: literal("none"),
  actions: literal("summary_only"),
  transport: literal("bundled_openai_compatible_apikey_v1"),
  provider_turns: literal(1),
  retries: literal(0),
  max_duration_ms: literal(60000),
  max_output_tokens: literal(4096),
  max_summary_bytes: literal(65536),
  context: literal("selected_report_only"),
})
export const POLICY = Object.freeze(
  Policy({
    kind: "report_only_v1",
    tools: "none",
    actions: "summary_only",
    transport: "bundled_openai_compatible_apikey_v1",
    provider_turns: 1,
    retries: 0,
    max_duration_ms: 60000,
    max_output_tokens: 4096,
    max_summary_bytes: 65536,
    context: "selected_report_only",
  }),
)
const ClaimCheck = object({
  name: id,
  claimed_outcome: enumeration("passed", "failed", "not_run"),
  evidence_refs: list(Ref),
})
const Claim = object({
  claimed_status: enumeration("submitted", "partial", "blocked", "failed"),
  summary: plainText,
  reported_checks: list(ClaimCheck, 64),
  blockers: list(plainText, 64),
  next_gate: plainText,
})
const AuthorizedRole = object({
  caller: Caller,
  purpose,
  task_ref: Ref,
  source_constraints_ref: Ref,
  action_ceiling: literal("read_only"),
})
const AuthorizedVector = object({
  contract: literal(C),
  sender: Sender,
  workspace_binding: Workspace,
  roles: list(AuthorizedRole, 4, 4),
})
const Batch = object({ contract: literal(C), sender: Sender, authorized_batch_vector_ref: Ref })
const Row = object({
  caller: Caller,
  purpose,
  assignment_revision: uint,
  phase: enumeration(
    "pending",
    "reserved",
    "running",
    "submitted",
    "partial",
    "blocked",
    "failed",
    "unknown",
    "terminated",
    "excluded",
  ),
  freshness: enumeration("unestablished", "fresh", "stale", "future"),
  source_state: enumeration("current", "missing", "denied", "mismatch", "unestablished"),
  source_manifest_ref: nullable(Ref),
  candidate_seal_ref: nullable(Ref),
  result_artifact_ref: nullable(Ref),
  claim: nullable(Claim),
  verification_refs: list(Ref),
  human_decision_refs: list(Ref),
  blockers: list(plainText, 64),
  next_gate: plainText,
})
const Basis = object({
  batch_ref: Ref,
  authorized_batch_vector_ref: Ref,
  composition_vector_ref: nullable(Ref),
  rows: list(Row, 4, 4),
  blockers: list(plainText, 64),
  next_gate: plainText,
})
const Report = object({
  contract: literal(C),
  batch_ref: Ref,
  basis_sha256: digest,
  logical_summary_key: digest,
  basis: Basis,
  summary_policy: SummaryPolicy,
  summary_utf8: reportText,
})
const Contribution = object({
  caller: Caller,
  assignment_revision: uint,
  seal_ref: Ref,
  result_artifact_ref: Ref,
  source_manifest_ref: Ref,
  consumption_ref: Ref,
})
const Exclusion = object({ assignment_id: id, decision_ref: Ref, reason: plainText })
const CompositionVector = object({
  contract: literal(C),
  run_id: id,
  composer_caller: Caller,
  composer_revision: uint,
  contributions: list(Contribution),
  exclusions: list(Exclusion),
})
const Configuration = object({ agent: id, provider_id: id, model_id: id, variant: literal("default") })
const ConnectionDescriptor = object({
  kind: literal("bundled_openai_compatible_apikey_v1"),
  adapter_build_ref: Ref,
  sdk_build_ref: Ref,
  endpoint,
  model_id: id,
  credential_ref: Ref,
  provenance_ref: Ref,
})
const Destination = object({
  kind: literal("djinn_native_report_v1"),
  receiver_id: uuid,
  directory: path,
  directory_device: u64,
  directory_inode: u64,
  socket,
  socket_device: u64,
  socket_inode: u64,
  runtime_id: uuid,
  session_id: ses,
  project_id: id,
  workspace_id: literal(null),
  context_generation: uuid,
  channel: literal("legacy_full_tui"),
  configuration_sha256: digest,
  connection_sha256: digest,
})
const Grant = object({
  receiver_id: uuid,
  sender: Sender,
  batch_ref: Ref,
  authorized_batch_vector_ref: Ref,
  summary_policy: SummaryPolicy,
  destination_ref: Ref,
  policy_sha256: digest,
  configuration_sha256: digest,
  connection_sha256: digest,
  not_before_unix_ms: uint,
  expires_at_unix_ms: uint,
})
const ConsentRecord = object({ consent_id: uuid, generation: positive, grant: Grant })
const Revocation = object({ consent_ref: Ref, revoked_at_unix_ms: uint })
const ReadAuthority = object({
  read_id: uuid,
  generation: positive,
  receiver_id: uuid,
  sender: Sender,
  delivery_key: digest,
  binding_sha256: digest,
  not_before_unix_ms: uint,
  expires_at_unix_ms: uint,
})
const Receive = object({
  contract: literal(N),
  delivery_key: digest,
  logical_summary_key: digest,
  basis_sha256: digest,
  report_ref: Ref,
  report_utf8: reportText,
  report_bytes: positive,
  report_sha256: digest,
  batch_ref: Ref,
  authorized_batch_vector_ref: Ref,
  sender: Sender,
  summary_policy: SummaryPolicy,
  destination: Destination,
  destination_ref: Ref,
  consent_ref: Ref,
  policy: Policy,
})
const Selector = object({
  contract: literal(N),
  receiver_id: uuid,
  delivery_key: digest,
  expected_binding_sha256: digest,
  read_authorization_ref: Ref,
})
const Message = object({ session_id: ses, message_id: msg, part_ids: list(prt, 1, 1), message_sha256: digest })
const EventRange = object({ aggregate_id: ses, first_seq: positive, last_seq: positive })
const Receipt = object({
  contract: literal(N),
  receipt_id: uuid,
  receiver_id: uuid,
  delivery_key: digest,
  binding_sha256: digest,
  report_ref: Ref,
  report_sha256: digest,
  report_bytes: positive,
  batch_ref: Ref,
  authorized_batch_vector_ref: Ref,
  destination_ref: Ref,
  consent_ref: Ref,
  policy_sha256: digest,
  acceptance_owner_generation: uuid,
  message: Message,
  event_range: EventRange,
  accepted_at_unix_ms: uint,
})
const Reason = enumeration(
  "consent_unavailable",
  "destination_mismatch",
  "configuration_mismatch",
  "ownership_unavailable",
  "provider_failed",
  "policy_violation",
  "timeout",
  "cancelled",
  "output_invalid",
  "storage_uncertain",
  "owner_lost",
  "automatic_unavailable",
)
const Scheduling = object({
  state: enumeration("intent", "waiting_idle", "claimed", "scheduled", "blocked", "unknown"),
  acceptance_owner_generation: uuid,
  claim_id: nullable(uuid),
  runtime_id: nullable(uuid),
  reason: nullable(Reason),
})
const Turn = object({
  state: enumeration("not_observed", "observed", "finished", "failed", "cancelled", "unknown"),
  turn_id: nullable(uuid),
  assistant_message_id: nullable(msg),
  reason: nullable(Reason),
})
const Publication = object({
  contract: literal(N),
  publication_id: uuid,
  delivery_key: digest,
  turn_id: uuid,
  session_id: ses,
  assistant_message_id: msg,
  parent_message_id: msg,
  summary_utf8: bodyText,
  summary_bytes: positive,
  summary_sha256: digest,
  message_sha256: digest,
  published_at_unix_ms: uint,
})
const Summary = object({
  state: enumeration("unestablished", "published"),
  publication_ref: nullable(Ref),
  publication: nullable(Publication),
})
const Status = object({
  contract: literal(N),
  receiver_id: uuid,
  delivery_key: digest,
  binding_sha256: digest,
  revision: positive,
  receipt_ref: Ref,
  message_presence: enumeration("complete", "missing", "mismatch"),
  scheduling: Scheduling,
  turn: Turn,
  summary: Summary,
})
const ErrorRecord = object({
  code: enumeration(
    "invalid_request",
    "unsupported_contract",
    "unsupported_receiver",
    "unauthorized",
    "receiver_mismatch",
    "destination_mismatch",
    "runtime_mismatch",
    "session_unavailable",
    "configuration_mismatch",
    "consent_unavailable",
    "consent_expired",
    "consent_revoked",
    "policy_unsupported",
    "hash_mismatch",
    "key_conflict",
    "capacity_exhausted",
    "storage_unavailable",
    "storage_inconsistent",
    "commit_unknown",
  ),
  delivery: enumeration("rejected", "unknown"),
  receipt_ref: nullable(Ref),
})
const ReceiveResult = object({
  type: literal("native_report_received"),
  receipt_ref: Ref,
  receipt: Receipt,
  status: Status,
})
const LookupResult = object({
  type: literal("native_report_lookup"),
  outcome: enumeration("found", "not_found"),
  receipt_ref: nullable(Ref),
  receipt: nullable(Receipt),
})
const StatusResult = object({
  type: literal("native_report_status"),
  outcome: enumeration("found", "not_found"),
  status: nullable(Status),
})
const UserInfo = object({
  id: msg,
  sessionID: ses,
  role: literal("user"),
  time: object({ created: uint }),
  agent: id,
  model: object({ providerID: id, modelID: id, variant: literal("default") }),
})
const AssistantInfo = object({
  id: msg,
  sessionID: ses,
  role: literal("assistant"),
  time: object({ created: uint, completed: uint }),
  parentID: msg,
  modelID: id,
  providerID: id,
  mode: literal("report_only_v1"),
  agent: id,
  path: object({ cwd: path, root: path }),
  cost: literal(0),
  tokens: object({
    input: uint,
    output: uint,
    reasoning: literal(0),
    cache: object({ read: literal(0), write: literal(0) }),
  }),
  variant: literal("default"),
  finish: literal("stop"),
})
const NativeRequestTextPart = object({
  id: prt,
  messageID: msg,
  sessionID: ses,
  type: literal("text"),
  text: reportText,
  ignored: literal(true),
})
const NativeSummaryTextPart = object({ id: prt, messageID: msg, sessionID: ses, type: literal("text"), text: bodyText })

function choice<K extends string, T>(key: K, alternatives: Record<string, Rule<T>>): Rule<T> {
  return (value) => {
    requireValue(typeof value === "object" && value !== null && !Array.isArray(value), "object")
    const selected = (value as Record<string, unknown>)[key]
    requireValue(typeof selected === "string" && Object.hasOwn(alternatives, selected), "discriminator")
    return alternatives[selected](value)
  }
}
// Explicit union rule retains narrow DTO variants without importing native/runtime schemas.
const NativeMessage: Rule<ReturnType<typeof UserMessage> | ReturnType<typeof AssistantMessage>> = (value) => {
  requireValue(typeof value === "object" && value !== null && "info" in value, "message")
  const info = value.info
  requireValue(typeof info === "object" && info !== null && "role" in info, "message")
  return info.role === "user" ? UserMessage(value) : AssistantMessage(value)
}
const UserMessage = object({ info: UserInfo, parts: list(NativeRequestTextPart, 1, 1) })
const AssistantMessage = object({ info: AssistantInfo, parts: list(NativeSummaryTextPart, 1, 1) })
type ResultUnion = ReturnType<typeof ReceiveResult> | ReturnType<typeof LookupResult> | ReturnType<typeof StatusResult>
const Result = choice<"type", ResultUnion>("type", {
  native_report_received: ReceiveResult,
  native_report_lookup: LookupResult,
  native_report_status: StatusResult,
})
type RequestUnion =
  | { version: 1; id: string; method: "handoff_receive"; params: ReturnType<typeof Receive> }
  | { version: 1; id: string; method: "handoff_lookup" | "handoff_status"; params: ReturnType<typeof Selector> }
const Request = choice<"method", RequestUnion>("method", {
  handoff_receive: object({ version: literal(1), id: uuid, method: literal("handoff_receive"), params: Receive }),
  handoff_lookup: object({ version: literal(1), id: uuid, method: literal("handoff_lookup"), params: Selector }),
  handoff_status: object({ version: literal(1), id: uuid, method: literal("handoff_status"), params: Selector }),
})
const Reply = object({
  version: literal(1),
  id: nullable(uuid),
  runtime_id: uuid,
  result: nullable(Result),
  error: nullable(ErrorRecord),
})
const Capability = nullable(
  object({
    contract: literal(N),
    receiver_id: uuid,
    receive: bool,
    lookup: bool,
    status: bool,
    automatic_report: bool,
    max_report_bytes: literal(65536),
  }),
)

export const schemas = {
  Ref,
  Caller,
  Sender,
  Workspace,
  SummaryPolicy,
  ClaimCheck,
  Claim,
  AuthorizedRole,
  AuthorizedVector,
  Batch,
  Row,
  Basis,
  Report,
  Contribution,
  Exclusion,
  CompositionVector,
  Configuration,
  ConnectionDescriptor,
  Policy,
  Destination,
  Grant,
  ConsentRecord,
  Revocation,
  ReadAuthority,
  Receive,
  Selector,
  Message,
  EventRange,
  Receipt,
  Scheduling,
  Turn,
  Publication,
  Summary,
  Status,
  Error: ErrorRecord,
  ReceiveResult,
  LookupResult,
  StatusResult,
  Result,
  Request,
  Reply,
  Capability,
  UserInfo,
  AssistantInfo,
  NativeRequestTextPart,
  NativeSummaryTextPart,
  NativeMessage,
  DeliveryKey: object({ logical_summary_key: digest, destination_ref: Ref }),
  SummaryKey: object({ batch_ref: Ref, basis_sha256: digest, summary_policy: SummaryPolicy }),
} as const

export type TypeName = keyof typeof schemas
export type Dto<K extends TypeName> = ReturnType<(typeof schemas)[K]>
export const domains = {
  [N]: {
    configuration: "Configuration",
    connection: "ConnectionDescriptor",
    policy: "Policy",
    destination: "Destination",
    consent: "ConsentRecord",
    "read-authority": "ReadAuthority",
    binding: "Receive",
    "delivery-key": "DeliveryKey",
    message: "NativeMessage",
    receipt: "Receipt",
    summary: "Publication",
  },
  [C]: {
    "authorized-vector": "AuthorizedVector",
    batch: "Batch",
    basis: "Basis",
    report: "Report",
    "summary-key": "SummaryKey",
    "composition-vector": "CompositionVector",
  },
} as const satisfies Record<string, Record<string, TypeName>>
