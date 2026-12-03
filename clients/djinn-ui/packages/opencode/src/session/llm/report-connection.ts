import { createOpenAICompatible } from "@ai-sdk/openai-compatible"
import type { LanguageModelV3, LanguageModelV3CallOptions, LanguageModelV3StreamPart } from "@ai-sdk/provider"
import { stepCountIs, streamText } from "ai"
import { types } from "node:util"
import { body, check, object, reportSystem, reportTransport, text, uint, usage } from "./report-transport"

declare const capability: unique symbol
export type ReportConnection = { readonly [capability]: true }
export type ReportResult = { status: "success"; bytes: Uint8Array } | { status: "failed" | "unknown" }

type Selection = Readonly<{
  base: string
  model: string
  key: string
  revoked: AbortSignal
  // Opaque, verified host-owned identities, not synthesized version-string proofs.
  descriptor: object
  adapterBuild: object
  sdkBuild: object
  runtimeBuild: object
  credential: object
  provenance: object
  currentHostBinding: object
}>
const verifiedSelections = new WeakMap<object, Selection>()
const connections = new WeakMap<object, { selection: Selection; spent: boolean }>()

// No production caller can populate verifiedSelections. Parent-owned provisioning
// must establish actual build, credential and current-host bindings before wiring it.
function issue(authority: object): ReportConnection {
  const selection = verifiedSelections.get(authority)
  check(selection && !selection.revoked.aborted)
  check(typeof selection.key === "string" && /^[\x21-\x7e]{1,4096}$/.test(selection.key))
  check(/^[\x21-\x7e]{1,128}$/.test(selection.model))
  const token = Object.freeze({}) as ReportConnection
  connections.set(token, { selection: Object.freeze({ ...selection }), spent: false })
  return token
}

function telemetryGate() {
  check(!types.isProxy(globalThis))
  let current: object | null = globalThis
  let descriptor: PropertyDescriptor | undefined
  while (current) {
    check(!types.isProxy(current))
    const found = Object.getOwnPropertyDescriptor(current, "AI_SDK_TELEMETRY_INTEGRATIONS")
    if (found) {
      check(current === globalThis && Object.hasOwn(found, "value"))
      descriptor = found
      break
    }
    current = Object.getPrototypeOf(current)
  }
  // The SDK also spreads freshly created empty local arrays when the registry is
  // absent. Their inherited iterator must be ordinary too.
  check(!types.isProxy(Array.prototype))
  const iterator = Object.getOwnPropertyDescriptor(Array.prototype, Symbol.iterator)
  check(iterator && Object.hasOwn(iterator, "value") && iterator.value === arrayIterator)
  const registry: unknown = descriptor?.value
  if (registry == null) return
  check(!types.isProxy(registry) && Array.isArray(registry) && Object.getPrototypeOf(registry) === Array.prototype)
  const keys = Reflect.ownKeys(registry)
  check(keys.length === 1 && keys[0] === "length")
  check(Object.getOwnPropertyDescriptor(registry, "length")?.value === 0)
}
const arrayIterator = Array.prototype[Symbol.iterator]

function metadata(value: unknown, required = false) {
  if (value === undefined && !required) return
  const m = object(value, ["report"], ["report"])
  object(m.report, [])
  check(Buffer.byteLength(JSON.stringify(m)) <= 4096)
}

function response(value: unknown, outer: boolean) {
  const m = object(value, outer ? ["id", "timestamp", "modelId", "headers"] : ["type", "id", "timestamp", "modelId"])
  if (m.id !== undefined) check(typeof m.id === "string" && /^[\x21-\x7e]{1,128}$/.test(m.id))
  if (m.modelId !== undefined) check(typeof m.modelId === "string" && /^[\x21-\x7e]{1,128}$/.test(m.modelId))
  if (m.timestamp !== undefined)
    check(m.timestamp instanceof Date && Number.isFinite(m.timestamp.getTime()) && m.timestamp.getTime() >= 0)
  if (outer) {
    check(m.id !== undefined && m.modelId !== undefined && m.timestamp !== undefined)
    // The first-party transport exposes only this sanitized header to the SDK.
    const headers = object(m.headers, ["content-type"], ["content-type"])
    check(headers["content-type"] === "text/event-stream")
  }
}

function accounting(value: unknown, outer: boolean, total = false) {
  const u = object(
    value,
    outer
      ? [
          "inputTokens",
          "outputTokens",
          "totalTokens",
          "inputTokenDetails",
          "outputTokenDetails",
          "raw",
          "reasoningTokens",
          "cachedInputTokens",
        ]
      : ["inputTokens", "outputTokens", "raw"],
    outer
      ? ["inputTokens", "outputTokens", "totalTokens", "inputTokenDetails", "outputTokenDetails"]
      : ["inputTokens", "outputTokens", "raw"],
  )
  const input = outer
    ? object(
        u.inputTokenDetails,
        ["noCacheTokens", "cacheReadTokens", "cacheWriteTokens"],
        ["noCacheTokens", "cacheReadTokens", "cacheWriteTokens"],
      )
    : object(
        u.inputTokens,
        ["total", "noCache", "cacheRead", "cacheWrite"],
        ["total", "noCache", "cacheRead", "cacheWrite"],
      )
  const output = outer
    ? object(u.outputTokenDetails, ["textTokens", "reasoningTokens"], ["textTokens", "reasoningTokens"])
    : object(u.outputTokens, ["total", "text", "reasoning"], ["total", "text", "reasoning"])
  const i = outer ? u.inputTokens : input.total
  const o = outer ? u.outputTokens : output.total
  uint(i)
  uint(o)
  check(o <= 4096 && Number.isSafeInteger(i + o))
  check(input[outer ? "noCacheTokens" : "noCache"] === i)
  check(input[outer ? "cacheReadTokens" : "cacheRead"] === 0)
  check(input[outer ? "cacheWriteTokens" : "cacheWrite"] === undefined)
  check(output[outer ? "textTokens" : "text"] === o && output[outer ? "reasoningTokens" : "reasoning"] === 0)
  if (outer) check(u.totalTokens === i + o && u.reasoningTokens === 0 && u.cachedInputTokens === 0)
  if (!total) {
    const raw = usage(u.raw)
    check(raw.prompt_tokens === i && raw.completion_tokens === o)
  } else check(u.raw === undefined)
  return [i, o] as const
}

function guard(
  outer: boolean,
  fail: () => void,
  binding: { base: string; model: string; key: string; report: string },
) {
  let count = 0
  let phase = 0
  let id: unknown
  let summary = ""
  let pending = ""
  let seenMetadata = false
  let failed = false
  let tokens: readonly [number, number] | undefined
  function accept(value: unknown) {
    try {
      check(!failed && ++count <= 16384)
      const event = object(value, [
        "type",
        "warnings",
        "request",
        "id",
        "timestamp",
        "modelId",
        "delta",
        "text",
        "providerMetadata",
        "finishReason",
        "rawFinishReason",
        "usage",
        "totalUsage",
        "response",
      ])
      const kind = event.type
      if (kind === (outer ? "start" : "stream-start")) {
        object(event, outer ? ["type"] : ["type", "warnings"])
        check(phase === 0)
        if (!outer) check(Array.isArray(event.warnings) && event.warnings.length === 0)
        phase = 1
        return
      }
      if (outer && kind === "start-step") {
        object(event, ["type", "request", "warnings"])
        check(phase === 1 && Array.isArray(event.warnings) && event.warnings.length === 0)
        const request = object(event.request, ["body"], ["body"])
        body(JSON.stringify(request.body), binding)
        phase = 2
        return
      }
      if (!outer && kind === "response-metadata") {
        check(phase === 1 && !seenMetadata)
        response(event, false)
        seenMetadata = true
        return
      }
      if (kind === "text-start") {
        object(event, ["type", "id", "providerMetadata"])
        check(phase === (outer ? 2 : 1) && (outer || seenMetadata))
        check(typeof event.id === "string" && /^[\x21-\x7e]{1,128}$/.test(event.id))
        metadata(event.providerMetadata)
        id = event.id
        phase = 3
        return
      }
      if (kind === "text-delta") {
        object(event, ["type", "id", outer ? "text" : "delta", "providerMetadata"])
        check(phase === 3 && event.id === id)
        metadata(event.providerMetadata)
        const delta = outer ? event.text : event.delta
        check(typeof delta === "string" && delta.length <= 65536)
        const joined = pending + delta
        pending = /[\uD800-\uDBFF]$/.test(joined) ? joined.slice(-1) : ""
        const complete = pending ? joined.slice(0, -1) : joined
        text(complete)
        check(Buffer.byteLength(summary) + Buffer.byteLength(complete) <= 65536)
        summary += complete
        return
      }
      if (kind === "text-end") {
        object(event, ["type", "id", "providerMetadata"])
        check(phase === 3 && event.id === id && !pending && summary.length > 0)
        metadata(event.providerMetadata)
        phase = 4
        return
      }
      if (kind === (outer ? "finish-step" : "finish")) {
        object(
          event,
          outer
            ? ["type", "finishReason", "rawFinishReason", "usage", "providerMetadata", "response"]
            : ["type", "finishReason", "usage", "providerMetadata"],
        )
        check(phase === 4)
        if (outer) {
          check(event.finishReason === "stop" && event.rawFinishReason === "stop")
          response(event.response, true)
        } else {
          const reason = object(event.finishReason, ["unified", "raw"], ["unified", "raw"])
          check(reason.unified === "stop" && reason.raw === "stop")
        }
        tokens = accounting(event.usage, outer)
        metadata(event.providerMetadata, true)
        phase = 5
        return
      }
      if (outer && kind === "finish") {
        object(event, ["type", "finishReason", "rawFinishReason", "totalUsage"])
        check(phase === 5 && event.finishReason === "stop" && event.rawFinishReason === "stop")
        const total = accounting(event.totalUsage, true, true)
        check(tokens && total[0] === tokens[0] && total[1] === tokens[1])
        phase = 6
        return
      }
      throw new Error("report rejected")
    } catch {
      failed = true
      fail()
      throw new Error("report rejected")
    }
  }
  return {
    accept,
    end() {
      try {
        check(!failed && phase === (outer ? 6 : 5) && !pending && summary.length > 0)
        return new TextEncoder().encode(summary)
      } catch {
        failed = true
        fail()
        throw new Error("report rejected")
      }
    },
  }
}

function options(value: LanguageModelV3CallOptions, report: string) {
  const v = object(value, [
    "maxOutputTokens",
    "temperature",
    "topP",
    "topK",
    "presencePenalty",
    "frequencyPenalty",
    "stopSequences",
    "seed",
    "tools",
    "toolChoice",
    "responseFormat",
    "prompt",
    "providerOptions",
    "abortSignal",
    "headers",
    "includeRawChunks",
  ])
  check(v.maxOutputTokens === 4096 && v.abortSignal instanceof AbortSignal && !v.abortSignal.aborted)
  for (const key of [
    "temperature",
    "topP",
    "topK",
    "presencePenalty",
    "frequencyPenalty",
    "stopSequences",
    "seed",
    "responseFormat",
    "headers",
    "includeRawChunks",
  ])
    check(v[key] === undefined || (key === "includeRawChunks" && v[key] === false))
  check(v.tools === undefined || (Array.isArray(v.tools) && v.tools.length === 0))
  if (v.toolChoice !== undefined) check(object(v.toolChoice, ["type"], ["type"]).type === "none")
  if (v.providerOptions !== undefined) object(v.providerOptions, [])
  check(Array.isArray(v.prompt) && v.prompt.length === 2)
  const system = object(v.prompt[0], ["role", "content", "providerOptions"], ["role", "content"])
  check(system.role === "system" && system.content === reportSystem && system.providerOptions === undefined)
  const user = object(v.prompt[1], ["role", "content", "providerOptions"], ["role", "content"])
  check(
    user.role === "user" &&
      user.providerOptions === undefined &&
      Array.isArray(user.content) &&
      user.content.length === 1,
  )
  const content = object(user.content[0], ["type", "text", "providerOptions"], ["type", "text"])
  check(content.type === "text" && content.text === report && content.providerOptions === undefined)
}

export async function reportBytes(token: ReportConnection, report: string): Promise<ReportResult> {
  // WeakMap lookup never reads properties on a forged token (including a Proxy).
  const entry = connections.get(token)
  if (!entry || entry.spent) return { status: "failed" }
  entry.spent = true
  const deadline = performance.now() + 60000
  const controller = new AbortController()
  let failed = false
  let invoked = false
  let innerEOF = false
  let innerBytes: Uint8Array | undefined
  let reader: ReadableStreamDefaultReader<unknown> | undefined
  let modelReader: ReadableStreamDefaultReader<LanguageModelV3StreamPart> | undefined
  const work = new Set<Promise<unknown>>()
  const track = <T>(promise: Promise<T>) => {
    work.add(promise)
    void promise.finally(() => work.delete(promise)).catch(() => {})
    return promise
  }
  const fail = () => {
    failed = true
    invoked = true
    controller.abort()
  }
  const revoke = () => fail()
  const timer = setTimeout(fail, Math.max(0, deadline - performance.now()))
  entry.selection.revoked.addEventListener("abort", revoke, { once: true })
  let transport: ReturnType<typeof reportTransport> | undefined
  let completed = false
  let bytes: Uint8Array | undefined
  try {
    check(!entry.selection.revoked.aborted)
    check(typeof report === "string" && report.length > 0 && report.length <= 65536)
    text(report)
    const binding = { base: entry.selection.base, model: entry.selection.model, key: entry.selection.key, report }
    transport = reportTransport(binding, controller.signal, deadline, () => {
      failed = true
    })
    const model = createOpenAICompatible({
      name: "report",
      baseURL: binding.base,
      apiKey: binding.key,
      includeUsage: true,
      supportsStructuredOutputs: false,
      fetch: transport.fetch,
    }).chatModel(binding.model)
    const early = guard(false, fail, binding)
    const late = guard(true, fail, binding)
    const wrapped: LanguageModelV3 = {
      specificationVersion: "v3",
      provider: "report",
      modelId: binding.model,
      supportedUrls: {},
      async doGenerate() {
        fail()
        throw new Error("report rejected")
      },
      async doStream(call) {
        try {
          check(
            !failed &&
              !invoked &&
              !controller.signal.aborted &&
              !entry.selection.revoked.aborted &&
              performance.now() < deadline,
          )
          invoked = true
          options(call, report)
          const result = await track(Promise.resolve(model.doStream(call)))
          object(result, ["stream", "request", "response"])
          const request = object(result.request, ["body"], ["body"])
          body(JSON.stringify(request.body), binding)
          const response = object(result.response, ["headers"], ["headers"])
          check(object(response.headers, ["content-type"], ["content-type"])["content-type"] === "text/event-stream")
          modelReader = result.stream.getReader()
          const stream = new ReadableStream<LanguageModelV3StreamPart>({
            async pull(destination) {
              try {
                check(!failed && !controller.signal.aborted && performance.now() < deadline)
                const next = await track(modelReader!.read())
                check(!failed && performance.now() < deadline)
                if (next.done) {
                  innerBytes = early.end()
                  innerEOF = true
                  modelReader!.releaseLock()
                  modelReader = undefined
                  destination.close()
                  return
                }
                early.accept(next.value)
                destination.enqueue(next.value)
              } catch {
                fail()
                destination.error(new Error("report rejected"))
              }
            },
            cancel() {
              fail()
            },
          })
          return { ...result, stream }
        } catch {
          fail()
          throw new Error("report rejected")
        }
      },
    }
    const stopWhen = stepCountIs(1)
    // Collection of the selected SDK's integration snapshot is synchronous. Keep
    // this gate adjacent: no await or caller callback between gate and entry.
    telemetryGate()
    const result = streamText({
      model: wrapped,
      system: reportSystem,
      messages: [{ role: "user", content: report }],
      tools: {},
      activeTools: [],
      toolChoice: "none",
      maxRetries: 0,
      stopWhen,
      maxOutputTokens: 4096,
      abortSignal: controller.signal,
      onError: fail,
    })
    reader = result.fullStream.getReader()
    const consume = track(
      (async () => {
        while (true) {
          check(!failed && !controller.signal.aborted && performance.now() < deadline)
          const next = await reader!.read()
          check(!failed && performance.now() < deadline)
          if (next.done) break
          late.accept(next.value)
        }
        bytes = late.end()
        check(innerEOF && innerBytes && Buffer.from(bytes).equals(Buffer.from(innerBytes)))
        completed = true
      })(),
    )
    await Promise.race([
      consume,
      new Promise<void>((resolve) => {
        if (controller.signal.aborted) return resolve()
        controller.signal.addEventListener("abort", () => resolve(), { once: true })
      }),
    ])
    check(completed && !failed && !entry.selection.revoked.aborted && performance.now() < deadline)
  } catch {
    fail()
  } finally {
    if (failed || !completed) {
      fail()
      transport?.stop()
      if (reader) track(reader.cancel().catch(() => {}))
      if (modelReader) track(modelReader.cancel().catch(() => {}))
    }
    const end = Math.min(deadline, performance.now() + 1000)
    while ((work.size > 0 || (transport && !transport.settled())) && performance.now() < end) {
      await new Promise((resolve) => setTimeout(resolve, Math.min(5, Math.max(0, end - performance.now()))))
    }
    const settled = work.size === 0 && (!transport || transport.settled())
    if (reader && settled) {
      try {
        reader.releaseLock()
      } catch {}
    }
    if (modelReader && settled) {
      try {
        modelReader.releaseLock()
      } catch {}
    }
    transport?.dispose()
    clearTimeout(timer)
    entry.selection.revoked.removeEventListener("abort", revoke)
    if (!settled) return { status: "unknown" }
  }
  return completed && !failed && bytes ? { status: "success", bytes } : { status: "failed" }
}
