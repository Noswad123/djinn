/** Pure frozen-v1 codec. EVERY decoded value remains untrusted wire data, not evidence or a grant. */
import {
  byteLength,
  canonical,
  canonicalBytes,
  CodecError,
  FRAME_LIMIT,
  OBJECT_LIMIT,
  parseJson,
  rawHash,
  rawText,
  requireValue,
  utf8,
  utf8Hash,
} from "./handoff-delivery-codec/json"
import { C, domains, N, POLICY, schemas } from "./handoff-delivery-codec/schemas"
import type { Dto, TypeName } from "./handoff-delivery-codec/schemas"
import type { JsonValue } from "./handoff-delivery-codec/json"

export { C, N, POLICY, CodecError, canonical, canonicalBytes, parseJson, rawHash, utf8Hash }
export type { Dto, TypeName, JsonValue }
export type Namespace = typeof N | typeof C
export type Domain<X extends Namespace> = keyof (typeof domains)[X]
export type Untrusted<T> = { readonly trust: "untrusted_wire_data"; readonly value: T }
export type Receive = Dto<"Receive">
export type Receipt = Dto<"Receipt">
export type Status = Dto<"Status">
export type Publication = Dto<"Publication">
export type Request = Dto<"Request">
export type Reply = Dto<"Reply">
export type Report = Dto<"Report">

const isC = new Set<TypeName>([
  "Workspace",
  "AuthorizedRole",
  "AuthorizedVector",
  "Batch",
  "ClaimCheck",
  "Claim",
  "Row",
  "Basis",
  "Report",
  "Contribution",
  "Exclusion",
  "CompositionVector",
  "SummaryKey",
])
const frames = new Set<TypeName>(["Request", "Reply"])
const same = (a: unknown, b: unknown) => canonical(a) === canonical(b)
function equal(a: unknown, b: unknown, reason: string) {
  requireValue(same(a, b), reason)
}
function prefixed(namespace: Namespace, kind: string, value: unknown) {
  return utf8Hash(namespace + "/" + kind + "\n" + canonical(value))
}
function ref(namespace: Namespace, kind: string, value: unknown, id: string) {
  return { id, sha256: prefixed(namespace, kind, value) }
}
function compare(a: readonly string[], b: readonly string[]) {
  for (let i = 0; i < a.length; i++) {
    if (a[i] < b[i]) return -1
    if (a[i] > b[i]) return 1
  }
  return 0
}
function sorted<T>(values: readonly T[], key: (value: T) => string[]) {
  for (let i = 1; i < values.length; i++) requireValue(compare(key(values[i - 1]), key(values[i])) < 0, "sorted_unique")
}
const callerKey = (v: Dto<"Caller">) => [v.authority_id, v.run_id, v.assignment_id, v.attempt_id]
function roles(values: readonly { caller: Dto<"Caller">; purpose: Dto<"AuthorizedRole">["purpose"] }[]) {
  sorted(values, (v) => callerKey(v.caller))
  requireValue(
    values.filter((v) => v.purpose === "contribute").length === 2 &&
      values.filter((v) => v.purpose === "compose").length === 1 &&
      values.filter((v) => v.purpose === "verify").length === 1,
    "four_roles",
  )
  for (const value of values) {
    requireValue(
      value.caller.authority_id === values[0].caller.authority_id && value.caller.run_id === values[0].caller.run_id,
      "caller_binding",
    )
  }
}
function rawBody(text: string, count: number, digest: string) {
  requireValue(count >= 1 && count <= 65536 && byteLength(text) === count && utf8Hash(text) === digest, "raw_binding")
}
function destinationRef(value: Dto<"Ref">) {
  requireValue(/^[0-9a-f]{64}$/.test(value.id) && value.id === value.sha256, "destination_ref")
}
function receiptRef(value: Dto<"Receipt">) {
  return ref(N, "receipt", value, value.receipt_id)
}
function publicationRef(value: Dto<"Publication">) {
  return ref(N, "summary", value, value.publication_id)
}

function checkReceive(v: Receive) {
  rawBody(v.report_utf8, v.report_bytes, v.report_sha256)
  const d = prefixed(N, "destination", v.destination)
  equal(v.destination_ref, { id: d, sha256: d }, "destination_binding")
  equal(
    v.logical_summary_key,
    prefixed(C, "summary-key", {
      batch_ref: v.batch_ref,
      basis_sha256: v.basis_sha256,
      summary_policy: v.summary_policy,
    }),
    "summary_key",
  )
  requireValue(v.report_ref.id === v.logical_summary_key, "report_id")
  equal(
    v.delivery_key,
    prefixed(N, "delivery-key", { logical_summary_key: v.logical_summary_key, destination_ref: v.destination_ref }),
    "delivery_key",
  )
}
function checkReceipt(v: Receipt) {
  requireValue(v.report_bytes <= 65536, "report_limit")
  requireValue(
    v.event_range.last_seq === v.event_range.first_seq + 1 && v.event_range.aggregate_id === v.message.session_id,
    "event_range_binding",
  )
  destinationRef(v.destination_ref)
  requireValue(/^[0-9a-f]{64}$/.test(v.report_ref.id), "report_id")
  equal(
    v.delivery_key,
    prefixed(N, "delivery-key", { logical_summary_key: v.report_ref.id, destination_ref: v.destination_ref }),
    "delivery_key",
  )
  equal(v.policy_sha256, prefixed(N, "policy", POLICY), "policy_binding")
}
function checkStatus(v: Status) {
  const scheduling = v.scheduling
  const turn = v.turn
  const ids = [scheduling.claim_id, scheduling.runtime_id, turn.turn_id, turn.assistant_message_id]
  requireValue(ids.every((id) => id === null) || ids.every((id) => id !== null), "claim_ids")
  if (scheduling.state === "intent" || scheduling.state === "waiting_idle")
    requireValue(
      ids.every((id) => id === null),
      "preclaim_ids",
    )
  if (["claimed", "scheduled"].includes(scheduling.state) || ["observed", "finished"].includes(turn.state))
    requireValue(
      ids.every((id) => id !== null),
      "claimed_ids",
    )
  const published = v.summary.state === "published"
  requireValue(published === (turn.state === "finished"), "finished_publication")
  if (!published)
    requireValue(v.summary.publication === null && v.summary.publication_ref === null, "unpublished_nulls")
  else {
    const p = v.summary.publication
    requireValue(p !== null && v.summary.publication_ref !== null, "published_fields")
    equal(v.summary.publication_ref, publicationRef(p), "publication_ref")
    requireValue(
      p.delivery_key === v.delivery_key &&
        p.turn_id === turn.turn_id &&
        p.assistant_message_id === turn.assistant_message_id,
      "publication_status_binding",
    )
  }
}
function checkNative(v: Dto<"NativeMessage">) {
  const p = v.parts[0]
  requireValue(p.messageID === v.info.id && p.sessionID === v.info.sessionID, "native_links")
  if (v.info.role === "assistant")
    requireValue(v.info.parentID !== v.info.id && v.info.time.completed >= v.info.time.created, "assistant_time_parent")
}

/** Every child shape is already closed; walk known children to apply their local invariants too. */
function relations(type: TypeName, v: Dto<TypeName>) {
  function walk(value: unknown): void {
    if (Array.isArray(value)) {
      for (const item of value) walk(item)
      return
    }
    if (typeof value !== "object" || value === null) return
    const r = value as Record<string, unknown>
    for (const child of Object.values(r)) walk(child)
    for (const key of ["evidence_refs", "verification_refs", "human_decision_refs"])
      if (Array.isArray(r[key])) sorted(r[key] as Dto<"Ref">[], (v) => [v.id, v.sha256])
    if (Array.isArray(r.reported_checks)) sorted(r.reported_checks as Dto<"ClaimCheck">[], (v) => [v.name])
    if ("not_before_unix_ms" in r && "expires_at_unix_ms" in r)
      requireValue(
        typeof r.not_before_unix_ms === "number" &&
          typeof r.expires_at_unix_ms === "number" &&
          r.not_before_unix_ms < r.expires_at_unix_ms,
        "interval",
      )
    if ("state" in r && "reason" in r) {
      const needs = r.state === "blocked" || r.state === "unknown" || r.state === "failed" || r.state === "cancelled"
      requireValue(needs === (r.reason !== null), "state_reason")
    }
    if ("claim_id" in r) {
      requireValue((r.claim_id === null) === (r.runtime_id === null), "scheduling_ids")
      if (r.state === "intent" || r.state === "waiting_idle") requireValue(r.claim_id === null, "preclaim_ids")
      if (r.state === "claimed" || r.state === "scheduled") requireValue(r.claim_id !== null, "claimed_ids")
    }
    if ("assistant_message_id" in r && "state" in r) {
      requireValue((r.turn_id === null) === (r.assistant_message_id === null), "turn_ids")
      if (r.state === "observed" || r.state === "finished") requireValue(r.turn_id !== null, "claimed_ids")
    }
    if ("publication" in r && "publication_ref" in r) {
      const summary = value as Dto<"Summary">
      if (summary.state === "unestablished")
        requireValue(summary.publication === null && summary.publication_ref === null, "unpublished_nulls")
      else {
        requireValue(summary.publication !== null && summary.publication_ref !== null, "published_fields")
        equal(summary.publication_ref, publicationRef(summary.publication), "publication_ref")
      }
    }
    if ("first_seq" in r)
      requireValue(typeof r.first_seq === "number" && r.last_seq === r.first_seq + 1, "event_range_binding")
    if (r.contract === C && "roles" in r) {
      const a = value as Dto<"AuthorizedVector">
      roles(a.roles)
      for (const role of a.roles)
        requireValue(
          role.caller.authority_id === a.sender.controller_authority_id && role.caller.run_id === a.sender.run_id,
          "sender_caller",
        )
    }
    if ("rows" in r) roles((value as Dto<"Basis">).rows)
    if (r.contract === C && "basis" in r) {
      const report = value as Report
      equal(report.batch_ref, report.basis.batch_ref, "basis_batch")
      equal(report.basis_sha256, prefixed(C, "basis", report.basis), "basis_hash")
      equal(
        report.logical_summary_key,
        prefixed(C, "summary-key", {
          batch_ref: report.batch_ref,
          basis_sha256: report.basis_sha256,
          summary_policy: report.summary_policy,
        }),
        "summary_key",
      )
    }
    if (r.contract === C && "contributions" in r) {
      const c = value as Dto<"CompositionVector">
      sorted(c.contributions, (v) => callerKey(v.caller))
      sorted(c.exclusions, (v) => [v.assignment_id])
      requireValue(c.composer_caller.run_id === c.run_id, "composition_run")
      for (const item of c.contributions) {
        requireValue(
          item.caller.run_id === c.run_id && item.caller.authority_id === c.composer_caller.authority_id,
          "composition_caller",
        )
        requireValue(!c.exclusions.some((v) => v.assignment_id === item.caller.assignment_id), "consumed_excluded")
      }
    }
    if ("grant" in r) {
      const grant = (value as Dto<"ConsentRecord">).grant
      destinationRef(grant.destination_ref)
      equal(grant.policy_sha256, prefixed(N, "policy", POLICY), "policy_binding")
    }
    if ("report_utf8" in r) checkReceive(value as Receive)
    if ("event_range" in r) checkReceipt(value as Receipt)
    if ("message_presence" in r) checkStatus(value as Status)
    if ("summary_utf8" in r && "summary_bytes" in r) {
      const p = value as Publication
      rawBody(p.summary_utf8, p.summary_bytes, p.summary_sha256)
      requireValue(p.parent_message_id !== p.assistant_message_id, "summary_parent")
    }
    if ("info" in r && "parts" in r) checkNative(value as Dto<"NativeMessage">)
    if (r.role === "assistant") {
      const a = value as Dto<"AssistantInfo">
      requireValue(a.time.completed >= a.time.created && a.id !== a.parentID, "assistant_time_parent")
    }
    if ("code" in r && "delivery" in r) {
      const e = value as Dto<"Error">
      requireValue((e.code === "commit_unknown") === (e.delivery === "unknown"), "error_delivery")
      if (e.code === "key_conflict") requireValue(e.receipt_ref !== null, "conflict_receipt")
    }
    if (r.type === "native_report_lookup") {
      const result = value as Dto<"LookupResult">
      if (result.outcome === "not_found")
        requireValue(result.receipt === null && result.receipt_ref === null, "lookup_absence")
      else {
        requireValue(result.receipt !== null && result.receipt_ref !== null, "lookup_found")
        equal(result.receipt_ref, receiptRef(result.receipt), "receipt_ref")
      }
    }
    if (r.type === "native_report_status")
      requireValue((r.outcome === "not_found") === (r.status === null), "status_absence")
    if (r.type === "native_report_received") {
      const result = value as Dto<"ReceiveResult">
      equal(result.receipt_ref, receiptRef(result.receipt), "receipt_ref")
      equal(result.status.receipt_ref, result.receipt_ref, "status_receipt")
      requireValue(
        result.status.receiver_id === result.receipt.receiver_id &&
          result.status.delivery_key === result.receipt.delivery_key &&
          result.status.binding_sha256 === result.receipt.binding_sha256 &&
          result.status.scheduling.acceptance_owner_generation === result.receipt.acceptance_owner_generation,
        "receipt_status_binding",
      )
      const p = result.status.summary.publication
      if (p)
        requireValue(
          p.session_id === result.receipt.message.session_id &&
            p.parent_message_id === result.receipt.message.message_id,
          "publication_parent",
        )
    }
    if ("version" in r && "result" in r) {
      requireValue((r.result === null) !== (r.error === null), "reply_union")
      if (r.result !== null) requireValue(r.id !== null, "success_correlation")
    }
    if ("automatic_report" in r) requireValue(!r.automatic_report || r.receive === true, "capability_consistency")
  }
  walk(v)
  // Standalone forms without a containing record still require their relationships.
  if (type === "Grant") {
    const g = v as Dto<"Grant">
    destinationRef(g.destination_ref)
    equal(g.policy_sha256, prefixed(N, "policy", POLICY), "policy_binding")
  }
  if (type === "DeliveryKey") destinationRef((v as Dto<"DeliveryKey">).destination_ref)
}

function validate<K extends TypeName>(type: K, value: unknown): Dto<K> {
  requireValue(typeof type === "string" && Object.hasOwn(schemas, type), "unknown_type")
  const text = canonical(value)
  requireValue(
    byteLength(text) + (frames.has(type) ? 1 : 0) <= (isC.has(type) ? OBJECT_LIMIT : FRAME_LIMIT),
    "size_limit",
  )
  const result = schemas[type](value) as Dto<K>
  relations(type, result)
  return result
}

export function decode<K extends TypeName>(type: K, raw: string | Uint8Array): Untrusted<Dto<K>> {
  const text = rawText(raw, isC.has(type) ? OBJECT_LIMIT : FRAME_LIMIT)
  if (frames.has(type)) requireValue(text.endsWith("\n") && !text.slice(0, -1).includes("\n"), "terminal_lf_frame")
  return { trust: "untrusted_wire_data", value: validate(type, parseJson(text)) }
}

export function encode<K extends TypeName>(type: K, value: unknown): Uint8Array {
  const result = validate(type, value)
  return utf8(canonical(result) + (frames.has(type) ? "\n" : ""))
}

export function hash<X extends Namespace>(namespace: X, kind: Domain<X>, value: unknown): string {
  requireValue(
    typeof namespace === "string" &&
      typeof kind === "string" &&
      Object.hasOwn(domains, namespace) &&
      Object.hasOwn(domains[namespace], kind),
    "unknown_domain",
  )
  const type = (domains[namespace] as Record<string, TypeName>)[String(kind)]
  return prefixed(namespace, String(kind), validate(type, value))
}

/** Selected in-memory comparison only; never a new wire DTO or an evidence/provenance constructor. */
export type Bindings = Partial<{
  [K in
    | "AuthorizedVector"
    | "Batch"
    | "Report"
    | "CompositionVector"
    | "Configuration"
    | "ConnectionDescriptor"
    | "Receive"
    | "ConsentRecord"
    | "ReadAuthority"
    | "Selector"
    | "Receipt"
    | "Status"
    | "Publication"]: Dto<K>
}> & {
  RequestMessage?: Dto<"NativeMessage">
  SummaryMessage?: Dto<"NativeMessage">
}
export function checkBindings(parts: Bindings): void {
  // This optional in-memory comparison API has the same 1-MiB data-only input budget.
  canonical(parts)
  for (const [key, value] of Object.entries(parts)) {
    requireValue(
      [
        "AuthorizedVector",
        "Batch",
        "Report",
        "CompositionVector",
        "Configuration",
        "ConnectionDescriptor",
        "Receive",
        "ConsentRecord",
        "ReadAuthority",
        "Selector",
        "Receipt",
        "Status",
        "Publication",
        "RequestMessage",
        "SummaryMessage",
      ].includes(key),
      "binding_part",
    )
    validate(key === "RequestMessage" || key === "SummaryMessage" ? "NativeMessage" : (key as TypeName), value)
  }
  const {
    AuthorizedVector: vector,
    Batch: batch,
    Report: report,
    CompositionVector: composition,
    Configuration: config,
    ConnectionDescriptor: connection,
    Receive: receive,
    ConsentRecord: consent,
    ReadAuthority: read,
    Selector: selector,
    Receipt: receipt,
    Status: status,
    Publication: publication,
    RequestMessage: requestMessage,
    SummaryMessage: summaryMessage,
  } = parts
  if (requestMessage) requireValue(requestMessage.info.role === "user", "request_message_role")
  if (summaryMessage) requireValue(summaryMessage.info.role === "assistant", "summary_message_role")
  if (config && connection) requireValue(config.model_id === connection.model_id, "connection_model")
  if (report && batch) {
    equal(report.batch_ref.sha256, hash(C, "batch", batch), "batch_hash")
    equal(report.basis.authorized_batch_vector_ref, batch.authorized_batch_vector_ref, "batch_vector")
  }
  if (vector && receive) {
    equal(receive.sender, vector.sender, "vector_sender")
    equal(receive.authorized_batch_vector_ref.sha256, hash(C, "authorized-vector", vector), "authorized_vector_ref")
  }
  if (vector && batch) {
    equal(batch.sender, vector.sender, "batch_sender")
    equal(batch.authorized_batch_vector_ref.sha256, hash(C, "authorized-vector", vector), "authorized_vector_ref")
  }
  if (receive) {
    if (report) {
      equal(receive.report_ref, ref(C, "report", report, report.logical_summary_key), "report_ref")
      equal(receive.report_utf8, report.summary_utf8, "rendered_report")
      equal(receive.logical_summary_key, report.logical_summary_key, "logical_key")
      equal(receive.batch_ref, report.batch_ref, "batch_ref")
      equal(receive.authorized_batch_vector_ref, report.basis.authorized_batch_vector_ref, "authorized_vector_ref")
    }
    if (batch) {
      equal(receive.batch_ref.sha256, hash(C, "batch", batch), "batch_hash")
      equal(receive.sender, batch.sender, "batch_sender")
      equal(receive.authorized_batch_vector_ref, batch.authorized_batch_vector_ref, "batch_vector")
    }
    if (config) equal(receive.destination.configuration_sha256, hash(N, "configuration", config), "configuration_ref")
    if (connection) equal(receive.destination.connection_sha256, hash(N, "connection", connection), "connection_ref")
    if (consent) {
      equal(receive.consent_ref, ref(N, "consent", consent, consent.consent_id), "consent_ref")
      const g = consent.grant
      for (const key of [
        "sender",
        "batch_ref",
        "authorized_batch_vector_ref",
        "summary_policy",
        "destination_ref",
      ] as const)
        equal(receive[key], g[key], "grant_binding")
      requireValue(
        g.receiver_id === receive.destination.receiver_id &&
          g.configuration_sha256 === receive.destination.configuration_sha256 &&
          g.connection_sha256 === receive.destination.connection_sha256 &&
          g.policy_sha256 === hash(N, "policy", receive.policy),
        "grant_destination",
      )
    }
    if (receipt) {
      equal(receipt.binding_sha256, hash(N, "binding", receive), "binding_hash")
      for (const key of [
        "delivery_key",
        "report_ref",
        "report_bytes",
        "report_sha256",
        "batch_ref",
        "authorized_batch_vector_ref",
        "destination_ref",
        "consent_ref",
      ] as const)
        equal(receipt[key], receive[key], "receipt_receive")
      requireValue(
        receipt.receiver_id === receive.destination.receiver_id &&
          receipt.message.session_id === receive.destination.session_id,
        "receipt_destination",
      )
    }
    if (requestMessage) {
      requireValue(requestMessage.info.role === "user", "request_message_role")
      equal(requestMessage.parts[0].text, receive.report_utf8, "request_text")
      equal(requestMessage.info.sessionID, receive.destination.session_id, "request_session")
    }
    if (read)
      requireValue(
        read.receiver_id === receive.destination.receiver_id &&
          read.delivery_key === receive.delivery_key &&
          read.binding_sha256 === hash(N, "binding", receive) &&
          same(read.sender, receive.sender),
        "read_binding",
      )
  }
  if (report && composition)
    equal(report.basis.composition_vector_ref?.sha256, hash(C, "composition-vector", composition), "composition_ref")
  if (vector && report) {
    equal(
      report.basis.authorized_batch_vector_ref.sha256,
      hash(C, "authorized-vector", vector),
      "authorized_vector_ref",
    )
    equal(
      report.basis.rows.map((v) => ({ caller: v.caller, purpose: v.purpose })),
      vector.roles.map((v) => ({ caller: v.caller, purpose: v.purpose })),
      "authorized_rows",
    )
  }
  if (receipt && requestMessage) {
    equal(receipt.message.message_sha256, hash(N, "message", requestMessage), "request_message_hash")
    requireValue(
      receipt.message.message_id === requestMessage.info.id &&
        receipt.message.session_id === requestMessage.info.sessionID &&
        receipt.message.part_ids[0] === requestMessage.parts[0].id,
      "request_message_ids",
    )
  }
  if (receipt && status) {
    equal(status.receipt_ref, receiptRef(receipt), "receipt_ref")
    requireValue(
      status.receiver_id === receipt.receiver_id &&
        status.delivery_key === receipt.delivery_key &&
        status.binding_sha256 === receipt.binding_sha256 &&
        status.scheduling.acceptance_owner_generation === receipt.acceptance_owner_generation,
      "status_binding",
    )
  }
  if (receipt && read)
    requireValue(
      read.receiver_id === receipt.receiver_id &&
        read.delivery_key === receipt.delivery_key &&
        read.binding_sha256 === receipt.binding_sha256,
      "read_receipt_binding",
    )
  if (selector && read) {
    equal(selector.read_authorization_ref, ref(N, "read-authority", read, read.read_id), "read_authority_ref")
    requireValue(
      selector.receiver_id === read.receiver_id &&
        selector.delivery_key === read.delivery_key &&
        selector.expected_binding_sha256 === read.binding_sha256,
      "selector_read_binding",
    )
  }
  if (selector && receipt)
    requireValue(
      selector.receiver_id === receipt.receiver_id &&
        selector.delivery_key === receipt.delivery_key &&
        selector.expected_binding_sha256 === receipt.binding_sha256,
      "selector_receipt_binding",
    )
  if (selector && status)
    requireValue(
      selector.receiver_id === status.receiver_id &&
        selector.delivery_key === status.delivery_key &&
        selector.expected_binding_sha256 === status.binding_sha256,
      "selector_status_binding",
    )
  if (publication && summaryMessage) {
    requireValue(summaryMessage.info.role === "assistant", "summary_message_role")
    equal(publication.message_sha256, hash(N, "message", summaryMessage), "summary_message_hash")
    requireValue(
      publication.assistant_message_id === summaryMessage.info.id &&
        publication.parent_message_id === summaryMessage.info.parentID &&
        publication.session_id === summaryMessage.info.sessionID &&
        publication.summary_utf8 === summaryMessage.parts[0].text,
      "summary_message_binding",
    )
  }
  if (publication && receipt)
    requireValue(
      publication.parent_message_id === receipt.message.message_id &&
        publication.session_id === receipt.message.session_id &&
        publication.delivery_key === receipt.delivery_key,
      "summary_parent",
    )
  if (publication && status) equal(status.summary.publication, publication, "status_publication")
  for (const message of [requestMessage, summaryMessage])
    if (message) {
      if (config) {
        const i = message.info
        requireValue(i.agent === config.agent, "message_agent")
        const provider = i.role === "user" ? i.model.providerID : i.providerID
        const model = i.role === "user" ? i.model.modelID : i.modelID
        requireValue(provider === config.provider_id && model === config.model_id, "message_configuration")
      }
      if (receive) {
        requireValue(message.info.sessionID === receive.destination.session_id, "message_destination")
        if (message.info.role === "assistant")
          requireValue(
            message.info.path.cwd === receive.destination.directory &&
              message.info.path.root === receive.destination.directory,
            "message_path",
          )
      }
    }
}

export * as HandoffDeliveryCodec from "./handoff-delivery-codec"
