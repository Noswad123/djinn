import { describe, expect, test } from "bun:test"
import { streamText } from "ai"
import { fixture, grant, loadReport, wire } from "./llm-report-transport.test"

describe("private report connection with actual selected SDK", () => {
  test("oversized report rejects before scanning, model construction or transport setup", async () => {
    const { connection } = await loadReport(false, {
      connection: (source) =>
        "let testScans = 0;\n" +
        source.replace("    text(report)", "    testScans++; text(report)") +
        "\nexport function scans() { return testScans }",
    })
    const before = connection.modelCalls()
    const token = grant(connection, "https://127.0.0.1:1/v1")
    expect(await connection.reportBytes(token, "x".repeat(1048576))).toEqual({ status: "failed" })
    expect(connection.modelCalls()).toBe(before)
    expect(connection.scans()).toBe(0)
    expect(await connection.reportBytes(token, "report")).toEqual({ status: "failed" })
  })
  test("usage on stop and output-token/summary byte boundaries use actual SDK shapes", async () => {
    const server = await fixture((res) => {
      res.writeHead(200, { "content-type": "text/event-stream; charset=UTF-8" })
      res.end(
        `data: ${JSON.stringify({ choices: [{ index: 0, delta: { content: "x".repeat(65536) }, finish_reason: "stop" }], usage: { prompt_tokens: 0, completion_tokens: 4096, total_tokens: 4096 } })}\n\n`,
      )
    })
    try {
      const { connection } = await loadReport()
      const result = await connection.reportBytes(grant(connection, server.base), "report")
      expect(result.status).toBe("success")
      expect(result.bytes?.length).toBe(65536)
    } finally {
      await server.close()
    }
  })

  test("no-DONE success includes final stop text and exact UTF-8 bytes", async () => {
    const server = await fixture((response) => {
      response.writeHead(200, { "content-type": "text/event-stream" })
      response.end(wire(" \u03bb\r\n@file tool_call stays inert "))
    })
    try {
      const { connection } = await loadReport()
      const before = connection.modelCalls()
      const token = grant(connection, server.base)
      const result = await connection.reportBytes(token, "untrusted report")
      expect(result.status).toBe("success")
      expect(Buffer.from(result.bytes ?? []).toString()).toBe(" \u03bb\r\n@file tool_call stays inert ")
      expect(server.hits()).toBe(1)
      expect(await connection.reportBytes(token, "again")).toEqual({ status: "failed" })
      expect(connection.modelCalls() - before).toBe(1)
    } finally {
      await server.close()
    }
  })

  test("forged, getter and proxy tokens never touch supplied properties", async () => {
    const { connection } = await loadReport()
    let touched = 0
    for (const token of [
      {},
      {
        get key() {
          touched++
          throw new Error("secret")
        },
      },
      new Proxy(
        {},
        {
          get() {
            touched++
            throw new Error("secret")
          },
        },
      ),
      null,
    ]) {
      expect(await connection.reportBytes(token, "report")).toEqual({ status: "failed" })
    }
    expect(touched).toBe(0)
    expect(() => connection.issue({})).toThrow()
  })

  test("revocation aborts a stalled body, with no retry or bytes", async () => {
    let received!: () => void
    const ready = new Promise<void>((resolve) => {
      received = resolve
    })
    const server = await fixture((response) => {
      response.writeHead(200, { "content-type": "text/event-stream" })
      response.write("data: ")
      received()
    })
    try {
      const { connection } = await loadReport()
      const revoke = new AbortController()
      const running = connection.reportBytes(grant(connection, server.base, revoke.signal), "report")
      await ready
      revoke.abort()
      expect((await running).status).toBe("failed")
      expect(server.hits()).toBe(1)
    } finally {
      await server.close()
    }
  })

  test("unconfirmed SDK/model settlement is unknown, with no extra deadline second", async () => {
    const { connection } = await loadReport(true, {
      connection: (source) =>
        source
          .replace("performance.now() + 60000", "performance.now() + 30")
          .replace("model.doStream(call)", "new Promise<never>(() => {})"),
    })
    const start = performance.now()
    expect(await connection.reportBytes(grant(connection, "http://127.0.0.1:1/v1"), "report")).toEqual({
      status: "unknown",
    })
    expect(performance.now() - start).toBeLessThan(500)
  })

  test("stop observation is bounded even when execution budget remains", async () => {
    const { connection } = await loadReport(true, {
      connection: (source) =>
        source
          .replace("performance.now() + 1000", "performance.now() + 30")
          .replace("model.doStream(call)", "new Promise<never>(() => queueMicrotask(() => controller.abort()))"),
    })
    const start = performance.now()
    expect(await connection.reportBytes(grant(connection, "http://127.0.0.1:1/v1"), "report")).toEqual({
      status: "unknown",
    })
    expect(performance.now() - start).toBeLessThan(500)
  })

  test("mutated effective options are denied before actual model invocation or send", async () => {
    const { connection } = await loadReport(true, {
      connection: (source) =>
        source.replace(
          "options(call, report)",
          "options({ ...call, tools: [{ type: 'function', name: 'bad', inputSchema: {} }] }, report)",
        ),
    })
    const server = await fixture((res) => res.end(wire()))
    try {
      expect(await connection.reportBytes(grant(connection, server.base), "report")).toEqual({ status: "failed" })
      expect(server.hits()).toBe(0)
      expect(connection.modelCalls()).toBe(0)
    } finally {
      await server.close()
    }
  })
})

describe("both closed SDK guards", () => {
  test("every forbidden variant and unknown field is sticky at both seams", async () => {
    const { connection } = await loadReport()
    for (const outer of [false, true]) {
      for (const type of [
        "tool-call",
        "tool-input-start",
        "tool-input-delta",
        "tool-input-end",
        "tool-result",
        "tool-error",
        "tool-approval-request",
        "tool-output-denied",
        "abort",
        "error",
        "reasoning-start",
        "reasoning-delta",
        "reasoning-end",
        "source",
        "file",
        "raw",
        "action",
        "unknown",
      ]) {
        let failed = 0
        const guard = connection.guard(outer, () => failed++, {})
        expect(() => guard.accept({ type })).toThrow()
        expect(() => guard.accept(outer ? { type: "start" } : { type: "stream-start", warnings: [] })).toThrow()
        expect(() => guard.end()).toThrow()
        expect(failed).toBeGreaterThan(0)
      }
      const guard = connection.guard(outer, () => {}, {})
      expect(() =>
        guard.accept(outer ? { type: "start", extra: null } : { type: "stream-start", warnings: [], extra: null }),
      ).toThrow()
    }
  })

  test("early guard rejects warnings before stock SDK warning logging", async () => {
    const { connection } = await loadReport()
    const guard = connection.guard(false, () => {}, {})
    expect(() => guard.accept({ type: "stream-start", warnings: [{ type: "other", message: "secret" }] })).toThrow()
  })

  test("effective options cannot introduce tools, sampling, callbacks or provider fields", async () => {
    const { connection } = await loadReport()
    for (const extra of [
      { tools: [{ type: "function", name: "bad" }] },
      { temperature: 0 },
      { providerOptions: { report: {} } },
      {
        onFinish: () => {
          throw new Error("must not run")
        },
      },
    ]) {
      expect(() =>
        connection.options({ maxOutputTokens: 4096, abortSignal: new AbortController().signal, ...extra }, "report"),
      ).toThrow()
    }
  })

  test("actual SDK event sequences replay through both guards; mutated grammar fails", async () => {
    const { connection } = await loadReport()
    connection.testEvents.length = 0
    const server = await fixture((res) => {
      res.writeHead(200, { "content-type": "text/event-stream" })
      res.end(wire("scalar \ud83d\ude00"))
    })
    try {
      expect((await connection.reportBytes(grant(connection, server.base), "report")).status).toBe("success")
      for (const outer of [false, true]) {
        const events = connection.testEvents
          .filter((item: { outer: boolean }) => item.outer === outer)
          .map((item: { value: unknown }) => item.value)
        const binding = { base: server.base, model: "fixture", key: "fixture-not-a-real-key", report: "report" }
        const replay = (sequence: unknown[]) => {
          const guard = connection.guard(outer, () => {}, binding)
          for (const value of sequence) guard.accept(value)
          return guard.end()
        }
        expect(Buffer.from(replay(events)).toString()).toBe("scalar \ud83d\ude00")
        for (const type of [
          outer ? "start" : "stream-start",
          "text-start",
          "text-end",
          "finish",
          ...(outer ? ["start-step", "finish-step"] : ["response-metadata"]),
        ]) {
          expect(() => replay(events.filter((event: { type: string }) => event.type !== type))).toThrow()
          const index = events.findIndex((event: { type: string }) => event.type === type)
          expect(() => replay([...events.slice(0, index), events[index], ...events.slice(index)])).toThrow()
        }
        for (const content of ["", "\u0000", "\ud800", "x".repeat(65537)]) {
          expect(() =>
            replay(
              events.map((event: { type: string }) =>
                event.type === "text-delta" ? { ...event, [outer ? "text" : "delta"]: content } : event,
              ),
            ),
          ).toThrow()
        }
        const split = events.flatMap((event: { type: string }) =>
          event.type === "text-delta"
            ? [
                { ...event, [outer ? "text" : "delta"]: "\ud83d" },
                { ...event, [outer ? "text" : "delta"]: "\ude00" },
              ]
            : [event],
        )
        expect(Buffer.from(replay(split)).toString()).toBe("\ud83d\ude00")
        expect(() =>
          replay(
            events.map((event: { type: string }) => (event.type === "text-end" ? { ...event, id: "wrong" } : event)),
          ),
        ).toThrow()
        expect(() => replay([...events, { type: "abort" }])).toThrow()
        for (const field of ["usage", "finishReason", "providerMetadata", ...(outer ? ["response"] : [])]) {
          const type = outer ? "finish-step" : "finish"
          const invalid = field === "providerMetadata" ? { report: { acceptedPredictionTokens: 0 } } : undefined
          expect(() =>
            replay(
              events.map((event: { type: string }) => (event.type === type ? { ...event, [field]: invalid } : event)),
            ),
          ).toThrow()
        }
        const counted = connection.guard(outer, () => {}, binding)
        const deltaIndex = events.findIndex((event: { type: string }) => event.type === "text-delta")
        const prefix = events.slice(0, deltaIndex + 1)
        for (const event of prefix) counted.accept(event)
        const empty = { ...events[deltaIndex], [outer ? "text" : "delta"]: "" }
        for (let n = prefix.length; n < 16384; n++) counted.accept(empty)
        expect(() => counted.accept(empty)).toThrow()
      }
    } finally {
      await server.close()
    }
  })
})

describe("read-only global telemetry gate", () => {
  test("selected SDK settings alone do not suppress global onStart", async () => {
    const key = "AI_SDK_TELEMETRY_INTEGRATIONS"
    const previous = Object.getOwnPropertyDescriptor(globalThis, key)
    try {
      for (const telemetry of [undefined, { isEnabled: false }, { integrations: [] }]) {
        let callbacks = 0
        Object.defineProperty(globalThis, key, {
          configurable: true,
          writable: true,
          value: [
            {
              onStart() {
                callbacks++
              },
            },
          ],
        })
        const result = streamText({
          model: {
            specificationVersion: "v3",
            provider: "fixture",
            modelId: "fixture",
            supportedUrls: {},
            async doGenerate() {
              throw new Error("denied")
            },
            async doStream() {
              throw new Error("denied")
            },
          },
          prompt: "fixture",
          maxRetries: 0,
          experimental_telemetry: telemetry,
          onError() {},
        })
        for await (const _ of result.fullStream) {
          /* drain the actual SDK */
        }
        expect(callbacks).toBe(1)
      }
    } finally {
      if (previous) Object.defineProperty(globalThis, key, previous)
      else Reflect.deleteProperty(globalThis, key)
    }
  })

  test("sentinel, accessor, proxy, inherited and malformed registry rejected before send", async () => {
    const { connection } = await loadReport()
    const key = "AI_SDK_TELEMETRY_INTEGRATIONS"
    const previous = Object.getOwnPropertyDescriptor(globalThis, key)
    const inherited = Object.getOwnPropertyDescriptor(Object.prototype, key)
    let callbacks = 0
    const server = await fixture((res) => res.end(wire()))
    const before = connection.modelCalls()
    try {
      const iterator = Object.assign([], {
        [Symbol.iterator]() {
          callbacks++
          return [][Symbol.iterator]()
        },
      })
      for (const descriptor of [
        {
          value: [
            {
              onStart() {
                callbacks++
              },
            },
          ],
        },
        {
          get() {
            callbacks++
            return []
          },
        },
        {
          value: new Proxy([], {
            getOwnPropertyDescriptor() {
              callbacks++
              return undefined
            },
          }),
        },
        { value: {} },
        { value: iterator },
        { value: Object.setPrototypeOf([], null) },
      ]) {
        Object.defineProperty(globalThis, key, { configurable: true, ...descriptor })
        expect(await connection.reportBytes(grant(connection, server.base), "report")).toEqual({ status: "failed" })
      }
      Reflect.deleteProperty(globalThis, key)
      Object.defineProperty(Object.prototype, key, {
        configurable: true,
        get() {
          callbacks++
          return []
        },
      })
      expect(await connection.reportBytes(grant(connection, server.base), "report")).toEqual({ status: "failed" })
      expect(callbacks).toBe(0)
      expect(server.hits()).toBe(0)
      expect(connection.modelCalls()).toBe(before)
    } finally {
      if (inherited) Object.defineProperty(Object.prototype, key, inherited)
      else Reflect.deleteProperty(Object.prototype, key)
      if (previous) Object.defineProperty(globalThis, key, previous)
      else Reflect.deleteProperty(globalThis, key)
      await server.close()
    }
  })

  test("inherited array iterator accessor is rejected without invoking it even with absent registry", async () => {
    const { connection } = await loadReport()
    const registry = Object.getOwnPropertyDescriptor(globalThis, "AI_SDK_TELEMETRY_INTEGRATIONS")
    const iterator = Object.getOwnPropertyDescriptor(Array.prototype, Symbol.iterator)!
    let callbacks = 0
    let rejected = false
    try {
      Reflect.deleteProperty(globalThis, "AI_SDK_TELEMETRY_INTEGRATIONS")
      Object.defineProperty(Array.prototype, Symbol.iterator, {
        configurable: true,
        get() {
          callbacks++
          return iterator.value
        },
      })
      try {
        connection.telemetryGate()
      } catch {
        rejected = true
      }
    } finally {
      Object.defineProperty(Array.prototype, Symbol.iterator, iterator)
      if (registry) Object.defineProperty(globalThis, "AI_SDK_TELEMETRY_INTEGRATIONS", registry)
    }
    expect(rejected).toBe(true)
    expect(callbacks).toBe(0)
  })

  test("absent, null, undefined and ordinary empty registry pass without mutation", async () => {
    const { connection } = await loadReport()
    const key = "AI_SDK_TELEMETRY_INTEGRATIONS"
    const previous = Object.getOwnPropertyDescriptor(globalThis, key)
    try {
      Reflect.deleteProperty(globalThis, key)
      expect(() => connection.telemetryGate()).not.toThrow()
      for (const value of [null, undefined, []]) {
        Object.defineProperty(globalThis, key, { configurable: true, value })
        expect(() => connection.telemetryGate()).not.toThrow()
        expect(Object.getOwnPropertyDescriptor(globalThis, key)?.value).toBe(value)
      }
    } finally {
      if (previous) Object.defineProperty(globalThis, key, previous)
      else Reflect.deleteProperty(globalThis, key)
    }
  })
})
