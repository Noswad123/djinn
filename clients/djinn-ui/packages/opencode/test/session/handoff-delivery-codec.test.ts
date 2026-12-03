import { describe, expect, test } from "bun:test"
import { readFileSync, lstatSync } from "node:fs"
import { createHash } from "node:crypto"
import { HandoffDeliveryCodec as Codec } from "../../src/session/handoff-delivery-codec"

type Node = { name: string; namespace: typeof Codec.N | typeof Codec.C; kind: string; payload: unknown; sha256: string }
type Fixture = {
  evidence_class: string
  application_conformance: string
  codec: { name: string; payload: unknown; canonical_utf8: string; bytes: number; sha256: string }[]
  raw_artifacts: { id: string; utf8: string; bytes: number; sha256: string }[]
  structured: Node[]
  invalid: { name: string; raw_utf8: string; reason: string }[]
  invalid_receive: { name: string; raw_utf8: string }[]
  semantic_catalog: { name: string; expected: string }[]
  scalar_boundaries: {
    fixture_only: boolean
    locations: string[]
    recipes: { bytes: number; repeat: { utf8: string; count: number }; scalar_outcome: string; sha256: string }[]
  }
  chain: {
    receive_request: { version: number; id: string; method: string; params_node: string }
    receive_reply: {
      version: number
      id: string
      runtime_id: string
      error: null
      result_type: string
      receipt_node: string
      receipt_ref: unknown
      status_name: string
    }
    lookup_selector: unknown
    lookup_result: { type: string; outcome: string; receipt_node: string; receipt_ref: unknown }
    statuses: Record<string, unknown>
  }
}
const fixtureURL = new URL("../fixtures/native-delivery-contract-v1-vectors.json", import.meta.url)
const fixtureBytes = readFileSync(fixtureURL)
// Test fixture recipes are not wire data. Every applicable materialized payload goes through the codec below.
const fixture = JSON.parse(fixtureBytes.toString("utf8")) as Fixture
const json = (value: unknown) => JSON.stringify(value)
// Fixture payloads intentionally start unknown. Compare their complete canonical data,
// rather than asserting a broad fixture cast to Bun's inferred expected DTO type.
function sameData(actual: unknown, expected: unknown) {
  expect(Codec.canonical(actual)).toBe(Codec.canonical(expected))
}
function node(name: string) {
  const value = fixture.structured.find((v) => v.name === name)
  if (!value) throw new Error(`Missing frozen node ${name}`)
  return value
}
function read<K extends Codec.TypeName>(name: string, type: K): Codec.Dto<K> {
  return Codec.decode(type, json(node(name).payload)).value
}
function hashNode(value: Node) {
  return value.namespace === Codec.N
    ? Codec.hash(Codec.N, value.kind as Codec.Domain<typeof Codec.N>, value.payload)
    : Codec.hash(Codec.C, value.kind as Codec.Domain<typeof Codec.C>, value.payload)
}
function receive() {
  return read("receive", "Receive")
}
function publication() {
  return read("publication", "Publication")
}
function status(name = "waiting") {
  return Codec.decode("Status", json(fixture.chain.statuses[name])).value
}
function request() {
  const r = fixture.chain.receive_request
  return { version: r.version, id: r.id, method: r.method, params: node(r.params_node).payload }
}
function reply() {
  const r = fixture.chain.receive_reply
  return {
    version: r.version,
    id: r.id,
    runtime_id: r.runtime_id,
    result: {
      type: r.result_type,
      receipt_ref: r.receipt_ref,
      receipt: node(r.receipt_node).payload,
      status: fixture.chain.statuses[r.status_name],
    },
    error: r.error,
  }
}
function decode<K extends Codec.TypeName>(type: K, value: unknown) {
  return Codec.decode(type, Codec.encode(type, value))
}
function boundReceive(text: string) {
  const r = receive()
  r.report_utf8 = text
  r.report_bytes = new TextEncoder().encode(text).length
  r.report_sha256 = Codec.utf8Hash(text)
  return r
}

describe("native delivery v1 pure untrusted codec", () => {
  test("independent regular fixture bytes match frozen digest, not regenerated expectations", () => {
    expect(lstatSync(fixtureURL).isFile()).toBe(true)
    expect(lstatSync(fixtureURL).isSymbolicLink()).toBe(false)
    expect(lstatSync(fixtureURL).nlink).toBe(1)
    expect(fixtureBytes.length).toBe(33085)
    expect(createHash("sha256").update(fixtureBytes).digest("hex")).toBe(
      "d7e1ac2b030676dd6c029f997037d07928336e694d6cf080e2f4603dcc44ca40",
    )
    expect(fixture.evidence_class).toBe("fixture")
    expect(fixture.application_conformance).toBe("pending")
  })

  for (const row of fixture.codec)
    test(`canonical/raw codec vector: ${row.name}`, () => {
      expect(Codec.canonical(row.payload)).toBe(row.canonical_utf8)
      expect(Codec.canonicalBytes(row.payload).length).toBe(row.bytes)
      expect(Codec.utf8Hash(Codec.canonical(row.payload))).toBe(row.sha256)
      sameData(Codec.parseJson(Codec.canonicalBytes(row.payload)), row.payload)
    })
  for (const row of fixture.raw_artifacts)
    test(`raw artifact through codec: ${row.id}`, () => {
      expect(new TextEncoder().encode(row.utf8).length).toBe(row.bytes)
      expect(Codec.utf8Hash(row.utf8)).toBe(row.sha256)
      expect(Codec.rawHash(new TextEncoder().encode(row.utf8))).toBe(row.sha256)
    })
  for (const row of fixture.structured)
    test(`closed domain/hash vector: ${row.name}`, () => {
      expect(hashNode(row)).toBe(row.sha256)
    })
  for (const row of fixture.invalid)
    test(`frozen malformed profile: ${row.name}`, () => {
      let failure: unknown
      try {
        Codec.parseJson(row.raw_utf8)
      } catch (error) {
        failure = error
      }
      expect(failure).toBeInstanceOf(Codec.CodecError)
      if (!(failure instanceof Codec.CodecError)) throw new Error("Malformed profile row was not rejected")
      expect(failure.reason).toBe(row.reason)
    })
  for (const row of fixture.invalid_receive)
    test(`complete frozen Receive negative: ${row.name}`, () => {
      expect(() => Codec.decode("Receive", row.raw_utf8)).toThrow(Codec.CodecError)
    })

  test("all fixture chain materializes into actual closed requests/results/replies/statuses", () => {
    sameData(decode("Request", request()).value, request())
    sameData(decode("Reply", reply()).value, reply())
    const selector = decode("Selector", fixture.chain.lookup_selector).value
    for (const method of ["handoff_lookup", "handoff_status"])
      expect(
        decode("Request", { version: 1, id: fixture.chain.receive_request.id, method, params: selector }).trust,
      ).toBe("untrusted_wire_data")
    const lookup = fixture.chain.lookup_result
    const result = {
      type: lookup.type,
      outcome: lookup.outcome,
      receipt_ref: lookup.receipt_ref,
      receipt: node(lookup.receipt_node).payload,
    }
    sameData(decode("LookupResult", result).value, result)
    for (const state of Object.values(fixture.chain.statuses)) {
      sameData(decode("Status", state).value, state)
      expect(decode("StatusResult", { type: "native_report_status", outcome: "found", status: state }).trust).toBe(
        "untrusted_wire_data",
      )
    }
    expect(() => Codec.decode("Request", json(fixture.chain.receive_request) + "\n")).toThrow()
    expect(() => Codec.decode("Reply", json(fixture.chain.receive_reply) + "\n")).toThrow()
    expect(() => Codec.decode("LookupResult", json(lookup))).toThrow()
  })

  test("fully supplied chain comparisons are pure consistency checks, never evidence/grants", () => {
    const parts: Codec.Bindings = {
      AuthorizedVector: read("authorized_vector", "AuthorizedVector"),
      Batch: read("batch", "Batch"),
      Report: read("report", "Report"),
      Configuration: read("configuration", "Configuration"),
      ConnectionDescriptor: read("connection", "ConnectionDescriptor"),
      Receive: receive(),
      ConsentRecord: read("consent", "ConsentRecord"),
      ReadAuthority: read("read_authority", "ReadAuthority"),
      Selector: decode("Selector", fixture.chain.lookup_selector).value,
      Receipt: read("receipt", "Receipt"),
      Status: status("finished"),
      Publication: publication(),
      RequestMessage: read("request_message", "NativeMessage"),
      SummaryMessage: read("summary_message", "NativeMessage"),
    }
    expect(Codec.checkBindings(parts)).toBeUndefined()
    expect(Codec.decode("Receipt", json(parts.Receipt)).trust).toBe("untrusted_wire_data")
    expect(Codec.decode("ConsentRecord", json(parts.ConsentRecord)).trust).toBe("untrusted_wire_data")
    const bad = structuredClone(parts)
    bad.RequestMessage!.parts[0].text += "changed"
    expect(() => Codec.checkBindings(bad)).toThrow()
    const bad2 = structuredClone(parts)
    bad2.Configuration!.agent = "another-agent"
    expect(() => Codec.checkBindings(bad2)).toThrow()
    const bad3 = structuredClone(parts)
    bad3.ReadAuthority!.sender.run_id = "other-run"
    expect(() => Codec.checkBindings(bad3)).toThrow()
  })

  for (const recipe of fixture.scalar_boundaries.recipes)
    for (const location of fixture.scalar_boundaries.locations) {
      test(`frozen scalar boundary ${recipe.bytes}: ${location}`, () => {
        const text = recipe.repeat.utf8.repeat(recipe.repeat.count)
        expect(Codec.utf8Hash(text)).toBe(recipe.sha256)
        expect(new TextEncoder().encode(text).length).toBe(recipe.bytes)
        const action = () => {
          if (location === "Report.summary_utf8") {
            const r = read("report", "Report")
            r.summary_utf8 = text
            return decode("Report", r)
          }
          if (location === "Receive.report_utf8") return decode("Receive", boundReceive(text))
          if (location === "Publication.summary_utf8") {
            const p = publication()
            p.summary_utf8 = text
            p.summary_bytes = recipe.bytes
            p.summary_sha256 = recipe.sha256
            return decode("Publication", p)
          }
          const m = read(
            location === "NativeRequestTextPart.text" ? "request_message" : "summary_message",
            "NativeMessage",
          )
          m.parts[0].text = text
          return decode("NativeMessage", m)
        }
        if (recipe.scalar_outcome === "accept") {
          expect(action().trust).toBe("untrusted_wire_data")
          if (location === "Receive.report_utf8") {
            // Rebound raw count/hash permits a scalar-only DTO check, not promotion of
            // this recipe into a report/basis/grant-qualified Receive. The original
            // frozen Report does NOT resolve to the repeated rendered bytes.
            expect(() =>
              Codec.checkBindings({ Report: read("report", "Report"), Receive: boundReceive(text) }),
            ).toThrow(Codec.CodecError)
          }
        } else expect(action).toThrow(Codec.CodecError)
      })
    }

  test("semantic catalog is explicitly NOT executed receiver/controller work", () => {
    expect(fixture.semantic_catalog).toHaveLength(13)
    expect(new Set(fixture.semantic_catalog.map((v) => v.name)).size).toBe(13)
    // No calls to runtime services: enumerating catalog text is not a success for these obligations.
    const accounting = { executed: 0, not_executed: fixture.semantic_catalog.map((v) => v.name) }
    expect(accounting.executed).toBe(0)
    expect(accounting.not_executed).toHaveLength(13)
  })

  test("Unicode is exact, strict UTF-8, BOM forbidden, unsafe raw numeric spellings reject", () => {
    for (const bytes of [[0xc0, 0xaf], [0xed, 0xa0, 0x80], [0xf4, 0x90, 0x80, 0x80], [0x80], [0xff], [0xe2, 0x82]])
      expect(() => Codec.parseJson(new Uint8Array(bytes))).toThrow()
    for (const raw of [
      '{"x":-1}',
      '{"x":+1}',
      '{"x":01}',
      '{"x":1E0}',
      '{"x":NaN}',
      '{"x":Infinity}',
      '{"x":"\\udfff"}',
      "\ufeff{}",
    ])
      expect(() => Codec.parseJson(raw)).toThrow()
    expect(() => Codec.parseJson(new Uint8Array([0xef, 0xbb, 0xbf, 0x7b, 0x7d]))).toThrow()
    expect(() => Codec.utf8Hash("\ud800")).toThrow()
    expect(Codec.canonical({ n: 9007199254740991 })).toBe('{"n":9007199254740991}')
    expect(Codec.canonical({ text: "é" })).not.toBe(Codec.canonical({ text: "e\u0301" }))
    expect(() => Codec.parseJson('{"id":1,"\\u0069d":2}')).toThrow()
    expect(() => Codec.canonical({ é: 1 })).toThrow()
    expect(Codec.canonical({ "2": 1, "10": 2 })).toBe('{"10":2,"2":1}')
  })

  test("data-only canonicalization never calls getters, toJSON or Proxy traps", () => {
    let calls = 0
    const value = Object.defineProperty({}, "x", {
      enumerable: true,
      get() {
        calls++
        return 1
      },
    })
    expect(() => Codec.canonical(value)).toThrow()
    expect(() =>
      Codec.canonical({
        toJSON() {
          calls++
          return 1
        },
      }),
    ).toThrow()
    const proxy = new Proxy(
      {},
      {
        getPrototypeOf() {
          calls++
          return null
        },
      },
    )
    expect(() => Codec.canonical(proxy)).toThrow()
    expect(calls).toBe(0)
    const cycle: unknown[] = []
    cycle.push(cycle)
    for (const invalid of [cycle, [undefined], Array(1), new Date(0), NaN, Infinity, -0, -1, 1.5, 1n, undefined])
      expect(() => Codec.canonical(invalid)).toThrow()
    expect(Codec.parseJson('{"__proto__":{"safe":true}}')).toEqual(JSON.parse('{"__proto__":{"safe":true}}'))
  })

  test("depth16, C canonical 1MiB and N frame512KiB include exact boundary bytes", () => {
    let nested: unknown = 0
    for (let i = 0; i < 16; i++) nested = [nested]
    sameData(Codec.parseJson(Codec.canonical(nested)), nested)
    expect(() => Codec.canonical([nested])).toThrow()
    expect(() => Codec.parseJson("[".repeat(17) + "0" + "]".repeat(17))).toThrow()
    const limit = { x: "x".repeat(1048576 - 8) }
    expect(Codec.canonicalBytes(limit).length).toBe(1048576)
    expect(() => Codec.canonical({ x: limit.x + "x" })).toThrow()
    const frame = new TextDecoder().decode(Codec.encode("Request", request()))
    const padded = " ".repeat(524288 - new TextEncoder().encode(frame).length) + frame
    sameData(Codec.decode("Request", padded).value, request())
    expect(() => Codec.decode("Request", " " + padded)).toThrow()
    expect(() => Codec.decode("Request", frame.slice(0, -1))).toThrow()
    expect(() => Codec.decode("Request", frame + "\n")).toThrow()
  })

  test("ordinary text remains 16KiB; text byte caps are not UTF-16 character counts", () => {
    const claim = read("report", "Report").basis.rows[0].claim!
    claim.summary = "x".repeat(16384)
    expect(decode("Claim", claim).value).toEqual(claim)
    claim.summary += "x"
    expect(() => decode("Claim", claim)).toThrow()
    expect(() => decode("Receive", boundReceive("雪".repeat(21846)))).toThrow()
    const white = boundReceive(" ")
    expect(decode("Receive", white).value.report_utf8).toBe(" ")
    expect(() => decode("Receive", boundReceive("\u0001"))).toThrow()
    expect(() => decode("Receive", boundReceive(""))).toThrow()
  })

  test("lossless canonical decimal u64 strings and lexical-only path/endpoint checks", () => {
    const d = read("destination", "Destination")
    expect(d.directory_device).toBe("9007199254740993")
    expect(d.directory_inode).toBe("18446744073709551615")
    for (const value of ["0", "18446744073709551615"])
      expect(decode("Destination", { ...d, directory_inode: value }).value.directory_inode).toBe(value)
    for (const value of ["18446744073709551616", "00", "01", "+1", "-0", "1e0", "1.0", " 1", 42])
      expect(() => decode("Destination", { ...d, directory_inode: value })).toThrow()
    for (const value of ["relative", "/a/../b", "/a/./b", "/a//b", "/a/", "/a\n"])
      expect(() => decode("Destination", { ...d, directory: value })).toThrow()
    expect(() => decode("Destination", { ...d, socket: "/" + "x".repeat(100) })).toThrow()
    const connection = read("connection", "ConnectionDescriptor")
    expect(
      decode("ConnectionDescriptor", { ...connection, endpoint: "HTTPS://Fixture.invalid/v1" }).value.endpoint,
    ).toBe("HTTPS://Fixture.invalid/v1")
    for (const endpoint of [
      "http://fixture.invalid",
      "https://user:pass@fixture.invalid",
      "https://fixture.invalid?x=1",
      "https://fixture.invalid#frag",
      "https://fixture.invalid?",
      " https://fixture.invalid",
    ])
      expect(() => decode("ConnectionDescriptor", { ...connection, endpoint })).toThrow()
    expect(decode("Destination", { ...d, directory: "/unresolved/symlink" }).trust).toBe("untrusted_wire_data")
  })

  test("complete nested closure/required-null/lists and sorted unique relations", () => {
    const r = receive()
    for (const mutation of [
      () => ({ ...r, composition_vector_ref: null }),
      () => ({ ...r, destination: { ...r.destination, extra: true } }),
      () => {
        const d: Record<string, unknown> = { ...r.destination }
        delete d.workspace_id
        return { ...r, destination: d }
      },
    ])
      expect(() => decode("Receive", mutation())).toThrow()
    const vector = read("authorized_vector", "AuthorizedVector")
    expect(() => decode("AuthorizedVector", { ...vector, roles: [...vector.roles].reverse() })).toThrow()
    expect(() =>
      decode("AuthorizedVector", { ...vector, roles: [vector.roles[0], vector.roles[0], ...vector.roles.slice(2)] }),
    ).toThrow()
    expect(() => decode("AuthorizedVector", { ...vector, roles: vector.roles.slice(1) })).toThrow()
    expect(() => decode("AuthorizedVector", { ...vector, sender: { ...vector.sender, run_id: "foreign" } })).toThrow()
    const row = read("report", "Report").basis.rows[0]
    expect(() => decode("Row", { ...row, blockers: Array(65).fill("blocked") })).toThrow()
    expect(() => decode("Row", { ...row, verification_refs: Array(257).fill(r.report_ref) })).toThrow()
    expect(() =>
      decode("Row", {
        ...row,
        verification_refs: [
          { id: "z", sha256: "0".repeat(64) },
          { id: "a", sha256: "0".repeat(64) },
        ],
      }),
    ).toThrow()
    expect(() => decode("Row", { ...row, caller: { ...row.caller, extra: true } })).toThrow()
  })

  test("all internal report/receive/native-message/receipt/publication invariants reject mismatches", () => {
    const r = receive()
    for (const patch of [
      { report_bytes: r.report_bytes + 1 },
      { report_sha256: "0".repeat(64) },
      { delivery_key: "0".repeat(64) },
      { logical_summary_key: "0".repeat(64) },
      { destination_ref: { ...r.destination_ref, id: "bad" } },
    ])
      expect(() => decode("Receive", { ...r, ...patch })).toThrow()
    const report = read("report", "Report")
    expect(() => decode("Report", { ...report, basis_sha256: "0".repeat(64) })).toThrow()
    expect(() => decode("Report", { ...report, basis: { ...report.basis, next_gate: "changed" } })).toThrow()
    const receipt = read("receipt", "Receipt")
    for (const event_range of [
      { ...receipt.event_range, first_seq: 0 },
      { ...receipt.event_range, last_seq: 13 },
      { ...receipt.event_range, aggregate_id: "ses_other" },
    ])
      expect(() => decode("Receipt", { ...receipt, event_range })).toThrow()
    const message = read("request_message", "NativeMessage")
    expect(() => decode("NativeMessage", { ...message, parts: [] })).toThrow()
    expect(() =>
      decode("NativeMessage", { ...message, parts: [{ ...message.parts[0], sessionID: "ses_other" }] }),
    ).toThrow()
    expect(() => decode("NativeMessage", { ...message, parts: [{ ...message.parts[0], ignored: false }] })).toThrow()
    const p = publication()
    expect(() => decode("Publication", { ...p, summary_sha256: "0".repeat(64) })).toThrow()
    expect(() => decode("Publication", { ...p, summary_bytes: p.summary_bytes + 1 })).toThrow()
    const a = read("summary_message", "NativeMessage")
    expect(() =>
      decode("NativeMessage", { ...a, info: { ...a.info, time: { created: 1300, completed: 1200 } } }),
    ).toThrow()
  })

  test("closed status/reply/outcome catalogs, required nulls and receipt refs", () => {
    const waiting = status()
    expect(() =>
      decode("Status", {
        ...waiting,
        scheduling: { ...waiting.scheduling, claim_id: "00000000-0000-4000-8000-000000000008" },
      }),
    ).toThrow()
    expect(() =>
      decode("Status", { ...waiting, scheduling: { ...waiting.scheduling, reason: "owner_lost" } }),
    ).toThrow()
    expect(() => decode("Status", { ...waiting, turn: { ...waiting.turn, state: "unknown", reason: null } })).toThrow()
    const finished = status("finished")
    expect(() => decode("Status", { ...finished, summary: { ...finished.summary, publication_ref: null } })).toThrow()
    expect(() => decode("Status", { ...finished, turn: { ...finished.turn, state: "not_observed" } })).toThrow()
    expect(
      decode("LookupResult", { type: "native_report_lookup", outcome: "not_found", receipt_ref: null, receipt: null })
        .trust,
    ).toBe("untrusted_wire_data")
    expect(decode("StatusResult", { type: "native_report_status", outcome: "not_found", status: null }).trust).toBe(
      "untrusted_wire_data",
    )
    expect(() =>
      decode("LookupResult", {
        type: "native_report_lookup",
        outcome: "not_found",
        receipt_ref: null,
        receipt: node("receipt").payload,
      }),
    ).toThrow()
    expect(
      decode("Reply", {
        version: 1,
        id: null,
        runtime_id: receive().destination.runtime_id,
        result: null,
        error: { code: "invalid_request", delivery: "rejected", receipt_ref: null },
      }).value.id,
    ).toBeNull()
    expect(() => decode("Error", { code: "commit_unknown", delivery: "rejected", receipt_ref: null })).toThrow()
    expect(() => decode("Error", { code: "storage_unavailable", delivery: "unknown", receipt_ref: null })).toThrow()
    expect(() => decode("Error", { code: "key_conflict", delivery: "rejected", receipt_ref: null })).toThrow()
    expect(() => decode("Error", { code: "session_busy", delivery: "rejected", receipt_ref: null })).toThrow()
    expect(() => decode("Reply", { ...reply(), result: null, error: null })).toThrow()
    expect(() => decode("Reply", { ...reply(), id: null })).toThrow()
    const value = reply()
    expect(() =>
      decode("Reply", { ...value, result: { ...value.result, receipt_ref: { id: "wrong", sha256: "0".repeat(64) } } }),
    ).toThrow()
  })

  test("remaining adjacent types/domains and unknown domains never widen compatibility", () => {
    const v = read("authorized_vector", "AuthorizedVector")
    const composition: Codec.Dto<"CompositionVector"> = {
      contract: Codec.C,
      run_id: v.sender.run_id,
      composer_caller: v.roles[2].caller,
      composer_revision: 1,
      contributions: [],
      exclusions: [{ assignment_id: "a", decision_ref: receive().batch_ref, reason: "fixture-only exclusion" }],
    }
    expect(decode("CompositionVector", composition).value).toEqual(composition)
    expect(Codec.hash(Codec.C, "composition-vector", composition)).toBe(
      createHash("sha256")
        .update(Codec.C + "/composition-vector\n" + Codec.canonical(composition))
        .digest("hex"),
    )
    expect(decode("Revocation", { consent_ref: receive().consent_ref, revoked_at_unix_ms: 1500 }).trust).toBe(
      "untrusted_wire_data",
    )
    expect(() => decode("ConsentRecord", { ...read("consent", "ConsentRecord"), generation: 0 })).toThrow()
    const grant = read("consent", "ConsentRecord").grant
    expect(() => decode("Grant", { ...grant, expires_at_unix_ms: grant.not_before_unix_ms })).toThrow()
    const caps = {
      contract: Codec.N,
      receiver_id: receive().destination.receiver_id,
      receive: true,
      lookup: true,
      status: true,
      automatic_report: false,
      max_report_bytes: 65536,
    }
    sameData(decode("Capability", caps).value, caps)
    expect(decode("Capability", null).value).toBeNull()
    expect(() => decode("Capability", { ...caps, receive: false, automatic_report: true })).toThrow()
    expect(() => Codec.hash(Codec.N, "basis" as Codec.Domain<typeof Codec.N>, {})).toThrow()
    expect(() => Codec.hash(Codec.C, "receipt" as Codec.Domain<typeof Codec.C>, {})).toThrow()
    expect(() => decode("Policy", { ...Codec.POLICY, transport: "legacy_ai_sdk" })).toThrow()
    expect(() => decode("Policy", { ...Codec.POLICY, tools: "read" })).toThrow()
  })

  test("byte-identical canonical roundtrips and IDs/text never trim or normalize", () => {
    const r = receive()
    expect(decode("Receive", r).value.destination.directory_inode).toBe(r.destination.directory_inode)
    const encoded = Codec.encode("Request", request())
    expect(Codec.encode("Request", Codec.decode("Request", encoded).value)).toEqual(encoded)
    const p = publication()
    expect(Codec.encode("Publication", Codec.decode("Publication", Codec.encode("Publication", p)).value)).toEqual(
      Codec.encode("Publication", p),
    )
    for (const bad of ["has space", "", "x".repeat(129), "控制"])
      expect(() => decode("Sender", { controller_authority_id: bad, run_id: "run" })).toThrow()
    expect(
      decode("Sender", { controller_authority_id: "!controller", run_id: "run" }).value.controller_authority_id,
    ).toBe("!controller")
  })

  test("fixture-only recipe and node indirections never become alternate wire fields", () => {
    const r = receive()
    for (const patch of [
      { params_node: "receive" },
      { receipt_node: "receipt" },
      { status_name: "waiting" },
      { repeat: { utf8: "x", count: 1 } },
    ])
      expect(() => decode("Receive", { ...r, ...patch })).toThrow()
    expect(() => decode("Receive", { ...r, report_utf8: fixture.scalar_boundaries.recipes[0].repeat })).toThrow()
    expect(() => Codec.hash("coven.handoff-reporting.v1" as typeof Codec.C, "basis", {})).toThrow()
    expect(() => Codec.utf8Hash(42 as unknown as string)).toThrow()
    expect(() => Codec.rawHash("bytes" as unknown as Uint8Array)).toThrow()
  })

  test("standalone state/required-null/sorting relations remain closed outside envelopes", () => {
    const waiting = status()
    expect(() => decode("Scheduling", { ...waiting.scheduling, state: "claimed" })).toThrow()
    expect(() => decode("Turn", { ...waiting.turn, state: "observed" })).toThrow()
    expect(() => decode("Summary", { state: "published", publication_ref: null, publication: null })).toThrow()
    const row = read("report", "Report").basis.rows[0]
    const omitted: Record<string, unknown> = { ...row }
    delete omitted.source_manifest_ref
    expect(() => decode("Row", omitted)).toThrow()
    const claim = row.claim!
    expect(() =>
      decode("Claim", { ...claim, reported_checks: [claim.reported_checks[0], claim.reported_checks[0]] }),
    ).toThrow()
    expect(() => decode("Claim", { ...claim, reported_checks: Array(65).fill(claim.reported_checks[0]) })).toThrow()
    expect(() =>
      decode("Reply", { ...reply(), error: { code: "invalid_request", delivery: "rejected", receipt_ref: null } }),
    ).toThrow()
    const workspace = read("authorized_vector", "AuthorizedVector").workspace_binding
    expect(decode("Workspace", workspace).value).toEqual(workspace)
    expect(() => decode("Workspace", { ...workspace, epoch_id: "1" })).toThrow()
  })

  test("every local bundle link is optional to resolve, but checked when supplied", () => {
    const report = read("report", "Report")
    const batch = read("batch", "Batch")
    expect(Codec.checkBindings({ Report: report, Batch: batch })).toBeUndefined()
    expect(() =>
      Codec.checkBindings({ Report: report, Batch: { ...batch, sender: { ...batch.sender, run_id: "foreign" } } }),
    ).toThrow()
    expect(() => Codec.checkBindings({ RequestMessage: read("summary_message", "NativeMessage") })).toThrow()
    expect(() => Codec.checkBindings({ SummaryMessage: read("request_message", "NativeMessage") })).toThrow()
    expect(() =>
      Codec.checkBindings({
        Configuration: read("configuration", "Configuration"),
        ConnectionDescriptor: { ...read("connection", "ConnectionDescriptor"), model_id: "foreign" },
      }),
    ).toThrow()
    const readAuthority = read("read_authority", "ReadAuthority")
    const selector = decode("Selector", fixture.chain.lookup_selector).value
    expect(() =>
      Codec.checkBindings({
        Selector: {
          ...selector,
          read_authorization_ref: { ...selector.read_authorization_ref, sha256: "0".repeat(64) },
        },
        ReadAuthority: readAuthority,
      }),
    ).toThrow()
    expect(() =>
      Codec.checkBindings({
        Selector: { ...selector, expected_binding_sha256: "0".repeat(64) },
        Receipt: read("receipt", "Receipt"),
      }),
    ).toThrow()
    expect(() =>
      Codec.checkBindings({
        Receipt: read("receipt", "Receipt"),
        ReadAuthority: { ...readAuthority, binding_sha256: "0".repeat(64) },
      }),
    ).toThrow()
    const vector = read("authorized_vector", "AuthorizedVector")
    expect(() =>
      Codec.checkBindings({
        AuthorizedVector: vector,
        Receive: { ...receive(), sender: { controller_authority_id: "foreign", run_id: "foreign" } },
      }),
    ).toThrow()
  })

  test("every object in every frozen structured node rejects an independently injected extra key", () => {
    let checked = 0
    for (const row of fixture.structured) {
      const payload = structuredClone(row.payload)
      const records: Record<string, unknown>[] = []
      function visit(value: unknown) {
        if (Array.isArray(value)) {
          value.forEach(visit)
          return
        }
        if (typeof value !== "object" || value === null) return
        const record = value as Record<string, unknown>
        records.push(record)
        Object.values(record).forEach(visit)
      }
      visit(payload)
      for (const record of records) {
        record.fixture_extra = true
        expect(() => hashNode({ ...row, payload })).toThrow(Codec.CodecError)
        delete record.fixture_extra
        checked++
      }
      expect(hashNode({ ...row, payload })).toBe(row.sha256)
    }
    expect(checked).toBeGreaterThan(100)
  })

  test("every explicit nullable field in frozen structured inputs is required, never omitted by default", () => {
    let checked = 0
    for (const row of fixture.structured) {
      const payload = structuredClone(row.payload)
      const nulls: { record: Record<string, unknown>; key: string }[] = []
      function visit(value: unknown) {
        if (Array.isArray(value)) {
          value.forEach(visit)
          return
        }
        if (typeof value !== "object" || value === null) return
        const record = value as Record<string, unknown>
        for (const [key, child] of Object.entries(record)) {
          if (child === null) nulls.push({ record, key })
          else visit(child)
        }
      }
      visit(payload)
      for (const { record, key } of nulls) {
        delete record[key]
        expect(() => hashNode({ ...row, payload })).toThrow(Codec.CodecError)
        record[key] = null
        checked++
      }
      expect(hashNode({ ...row, payload })).toBe(row.sha256)
    }
    expect(checked).toBeGreaterThan(20)
  })

  test("standalone and nested receipts bind digest-shaped logical IDs to delivery keys without a Receive", () => {
    const receipt = read("receipt", "Receipt")
    const invalid = [
      { ...receipt, report_ref: { ...receipt.report_ref, id: "not-a-digest" } },
      { ...receipt, report_ref: { ...receipt.report_ref, id: "0".repeat(64) } },
      { ...receipt, delivery_key: "0".repeat(64) },
    ]
    for (const bad of invalid) {
      expect(() => Codec.decode("Receipt", json(bad))).toThrow(Codec.CodecError)
      expect(() => Codec.encode("Receipt", bad)).toThrow(Codec.CodecError)
      expect(() => Codec.hash(Codec.N, "receipt", bad)).toThrow(Codec.CodecError)
      // Intentionally calculate a matching outer ref WITHOUT the typed receipt hasher.
      // Rejection must come from the inner invariant, not an unrelated stale receipt ref.
      const receipt_ref = {
        id: bad.receipt_id,
        sha256: createHash("sha256")
          .update(Codec.N + "/receipt\n" + Codec.canonical(bad))
          .digest("hex"),
      }
      const lookup = { type: "native_report_lookup", outcome: "found", receipt_ref, receipt: bad }
      expect(() => Codec.decode("LookupResult", json(lookup))).toThrow(Codec.CodecError)
      expect(() => Codec.encode("LookupResult", lookup)).toThrow(Codec.CodecError)
      const envelope = {
        version: 1,
        id: fixture.chain.receive_request.id,
        runtime_id: fixture.chain.receive_reply.runtime_id,
        result: lookup,
        error: null,
      }
      expect(() => Codec.decode("Reply", json(envelope) + "\n")).toThrow(Codec.CodecError)
    }
    const logical = { logical_summary_key: receipt.report_ref.id, destination_ref: receipt.destination_ref }
    expect(receipt.delivery_key).toBe(Codec.hash(Codec.N, "delivery-key", logical))
    expect(Codec.decode("Receipt", Codec.encode("Receipt", receipt)).trust).toBe("untrusted_wire_data")
  })

  for (const mode of ["map_getter", "map_method", "every_getter", "proxy_prototype"] as const)
    for (const entry of ["canonical", "canonicalBytes", "encode", "hash", "checkBindings"] as const)
      test(`P2 array prototype ${mode} stays inert at ${entry}`, () => {
        let calls = 0
        const report = read("report", "Report")
        const refs: Codec.Dto<"Ref">[] = []
        const prototype = Object.create(Array.prototype)
        if (mode === "proxy_prototype") {
          Object.setPrototypeOf(
            refs,
            new Proxy(prototype, {
              get(target, key, receiver) {
                calls++
                return Reflect.get(target, key, receiver)
              },
              getPrototypeOf(target) {
                calls++
                return Reflect.getPrototypeOf(target)
              },
            }),
          )
        } else if (mode === "map_method") {
          Object.defineProperty(prototype, "map", {
            value: function (this: unknown[], ...args: Parameters<typeof Array.prototype.map>) {
              calls++
              return Reflect.apply(Array.prototype.map, this, args)
            },
          })
          Object.setPrototypeOf(refs, prototype)
        } else {
          Object.defineProperty(prototype, mode === "map_getter" ? "map" : "every", {
            get() {
              calls++
              return mode === "map_getter" ? Array.prototype.map : Array.prototype.every
            },
          })
          Object.setPrototypeOf(refs, prototype)
        }
        report.basis.rows[0].claim!.reported_checks[0].evidence_refs = refs
        let failure: unknown
        try {
          if (entry === "canonical") Codec.canonical(report)
          else if (entry === "canonicalBytes") Codec.canonicalBytes(report)
          else if (entry === "encode") Codec.encode("Report", report)
          else if (entry === "hash") Codec.hash(Codec.C, "report", report)
          else Codec.checkBindings({ Report: report })
        } catch (error) {
          failure = error
        }
        expect(calls).toBe(0)
        expect(failure).toBeInstanceOf(Codec.CodecError)
      })

  function paddedFrame(size: number) {
    const frame = Codec.encode("Request", request())
    const bytes = new Uint8Array(size)
    bytes.fill(0x20)
    bytes.set(frame, size - frame.length)
    return bytes
  }

  test("P2 intrinsic frame bound rejects oversized bytes shadowing byteLength with zero", () => {
    const bytes = paddedFrame(524289)
    Object.defineProperty(bytes, "byteLength", { value: 0 })
    expect(() => Codec.decode("Request", bytes)).toThrow(Codec.CodecError)
  })

  for (const entry of ["decode", "parseJson", "rawHash"] as const)
    test(`P2 byteLength getter stays inert and rejects at ${entry}`, () => {
      let calls = 0
      const bytes = Codec.encode("Request", request())
      Object.defineProperty(bytes, "byteLength", {
        get() {
          calls++
          return 0
        },
      })
      let failure: unknown
      try {
        if (entry === "decode") Codec.decode("Request", bytes)
        else if (entry === "parseJson") Codec.parseJson(bytes)
        else Codec.rawHash(bytes)
      } catch (error) {
        failure = error
      }
      expect(calls).toBe(0)
      expect(failure).toBeInstanceOf(Codec.CodecError)
    })

  test("P2 intrinsic object bound rejects >1MiB bytes with a shadowed zero length", () => {
    const bytes = new Uint8Array(1048577)
    bytes.fill(0x20)
    bytes[0] = 0x7b
    bytes[1] = 0x7d
    Object.defineProperty(bytes, "byteLength", { value: 0 })
    expect(() => Codec.parseJson(bytes)).toThrow(Codec.CodecError)
  })

  for (const actualView of [false, true])
    for (const entry of ["decode", "parseJson", "rawHash"] as const)
      test(`P2 proxy prototype byte-input hooks stay inert (${actualView}, ${entry})`, () => {
        let calls = 0
        const prototype = new Proxy(
          {},
          {
            getPrototypeOf() {
              calls++
              return Uint8Array.prototype
            },
            get(_target, key) {
              calls++
              return key === "byteLength" ? 0 : undefined
            },
          },
        )
        const bytes = actualView ? Codec.encode("Request", request()) : Object.create(null)
        Object.setPrototypeOf(bytes, prototype)
        let failure: unknown
        try {
          if (entry === "decode") Codec.decode("Request", bytes)
          else if (entry === "parseJson") Codec.parseJson(bytes)
          else Codec.rawHash(bytes)
        } catch (error) {
          failure = error
        }
        expect(calls).toBe(0)
        expect(failure).toBeInstanceOf(Codec.CodecError)
      })

  test("P2 ordinary arrays and exact byte bounds preserve Uint8Array/Buffer subviews", () => {
    const report = read("report", "Report")
    sameData(decode("Report", report).value, report)
    expect(Codec.hash(Codec.C, "report", report)).toBe(node("report").sha256)
    const frame = paddedFrame(524288)
    sameData(Codec.decode("Request", frame).value, request())
    sameData(Codec.decode("Request", Buffer.from(frame)).value, request())
    const padded = Buffer.alloc(frame.length + 17, 0xff)
    padded.set(frame, 9)
    const view = padded.subarray(9, 9 + frame.length)
    sameData(Codec.decode("Request", view).value, request())
    expect(Codec.rawHash(view)).toBe(Codec.rawHash(frame))
    const raw = new TextEncoder().encode(Codec.canonical({ x: "x".repeat(1048576 - 8) }))
    expect(Codec.canonicalBytes(Codec.parseJson(raw)).length).toBe(1048576)
    expect(Codec.canonicalBytes(Codec.parseJson(Buffer.from(raw))).length).toBe(1048576)
  })

  for (const key of [
    "buffer",
    "byteOffset",
    "length",
    "constructor",
    Symbol.iterator,
    Symbol.species,
    Symbol.toStringTag,
  ])
    for (const entry of ["decode", "parseJson", "rawHash"] as const)
      test(`P2 raw input never invokes shadow ${String(key)} at ${entry}`, () => {
        let calls = 0
        const bytes = Codec.encode("Request", request())
        Object.defineProperty(bytes, key, {
          get() {
            calls++
            throw new Error("caller accessor executed")
          },
        })
        let failure: unknown
        try {
          if (entry === "decode") Codec.decode("Request", bytes)
          else if (entry === "parseJson") Codec.parseJson(bytes)
          else Codec.rawHash(bytes)
        } catch (error) {
          failure = error
        }
        expect(calls).toBe(0)
        expect(failure).toBeInstanceOf(Codec.CodecError)
      })

  test("P2 oversized frame byteLength getter is never consulted", () => {
    let calls = 0
    const bytes = paddedFrame(524289)
    Object.defineProperty(bytes, "byteLength", {
      get() {
        calls++
        return 0
      },
    })
    let failure: unknown
    try {
      Codec.decode("Request", bytes)
    } catch (error) {
      failure = error
    }
    expect(calls).toBe(0)
    expect(failure).toBeInstanceOf(Codec.CodecError)
  })

  test("P2 intrinsic byte brand rejects prototype-disguised non-Uint8Array views", () => {
    for (const value of [new Uint16Array([0x7b7d]), new DataView(new ArrayBuffer(2))]) {
      Object.setPrototypeOf(value, Uint8Array.prototype)
      expect(() => Codec.rawHash(value as unknown as Uint8Array)).toThrow(Codec.CodecError)
      expect(() => Codec.parseJson(value as unknown as Uint8Array)).toThrow(Codec.CodecError)
    }
    let calls = 0
    const proxied = new Proxy([], {
      getPrototypeOf() {
        calls++
        return Array.prototype
      },
    })
    expect(() => Codec.canonical(proxied)).toThrow(Codec.CodecError)
    expect(calls).toBe(0)
  })
})
