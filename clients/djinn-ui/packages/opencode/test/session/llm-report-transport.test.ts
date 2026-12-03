import { describe, expect, test } from "bun:test"
import { createServer } from "node:http"
import type { ServerResponse } from "node:http"
import https from "node:https"
import { mkdtemp, readFile, rm, statfs } from "node:fs/promises"
import { join } from "node:path"
import type { Duplex } from "node:stream"

const root = new URL("../../src/session/llm/", import.meta.url)
const transpiler = new Bun.Transpiler({ loader: "ts", target: "bun" })

export async function loadReport(
  local = true,
  rewrite: { connection?: (source: string) => string; transport?: (source: string) => string } = {},
) {
  const transport = await Bun.file(new URL("report-transport.ts", root)).text()
  const transportURL = `data:text/javascript;base64,${Buffer.from(
    transpiler.transformSync(
      "let testSends = 0;\n" +
        (rewrite.transport?.(transport) ?? transport)
          .replace('from "node:https"', local ? 'from "node:http"' : 'from "node:https"')
          .replace('url.protocol === "https:"', local ? 'url.protocol === "http:"' : 'url.protocol === "https:"')
          .replace("req = request(url,", "testSends++; req = request(url,") +
        "\nexport { entity, json, endpoint, frames }; export function sends() { return testSends };",
    ),
  ).toString("base64")}`
  const source = await Bun.file(new URL("report-connection.ts", root)).text()
  const connectionURL = `data:text/javascript;base64,${Buffer.from(
    transpiler.transformSync(
      "const testEvents: {outer: boolean; value: unknown}[] = []; let testModelCalls = 0;\n" +
        (rewrite.connection?.(source) ?? source)
          .replace('"./report-transport"', JSON.stringify(transportURL))
          .replace('"@ai-sdk/openai-compatible"', JSON.stringify(import.meta.resolve("@ai-sdk/openai-compatible")))
          .replace('"ai"', JSON.stringify(import.meta.resolve("ai")))
          .replace("model.doStream(call)", "(testModelCalls++, model.doStream(call))")
          .replace(
            "function accept(value: unknown) {",
            "function accept(value: unknown) { testEvents.push({outer, value});",
          ) +
        "\nexport { verifiedSelections, issue, telemetryGate, guard, options, testEvents }; export function modelCalls() { return testModelCalls };",
    ),
  ).toString("base64")}`
  return { transport: await import(transportURL), connection: await import(connectionURL) }
}

export function wire(content = "exact \u03bb\n", done = false, tokens = 0) {
  return (
    [
      { id: "reply", model: "fixture", created: 1, choices: [{ index: 0, delta: { role: "assistant" } }] },
      { choices: [{ index: 0, delta: { content }, finish_reason: "stop" }] },
      {
        choices: [],
        usage: {
          prompt_tokens: tokens,
          completion_tokens: tokens,
          total_tokens: tokens * 2,
          prompt_tokens_details: { cached_tokens: 0 },
          completion_tokens_details: { reasoning_tokens: 0 },
        },
      },
    ]
      .map((value) => `data: ${JSON.stringify(value)}\n\n`)
      .join("") + (done ? "data: [DONE]\n\n" : "")
  )
}

export async function fixture(handler: (response: ServerResponse) => void) {
  let hits = 0
  const server = createServer((request, response) => {
    hits++
    request.resume()
    handler(response)
  })
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve))
  const address = server.address()
  if (!address || typeof address === "string") throw new Error("fixture unavailable")
  return {
    base: `http://127.0.0.1:${address.port}/v1`,
    hits: () => hits,
    async close() {
      server.closeAllConnections()
      await new Promise<void>((resolve, reject) => server.close((error) => (error ? reject(error) : resolve())))
    },
  }
}

async function tlsFixture(handler: (response: ServerResponse) => void) {
  const parent = process.env.TMPDIR
  if (!parent) throw new Error("TLS fixtures require an isolated disk-backed TMPDIR")
  const disk = await statfs(parent)
  if ([0x01021994, 0x858458f6].includes(disk.type)) throw new Error("RAM-backed TLS fixture directory")
  const directory = await mkdtemp(join(parent, "arc0030-tls-"))
  const sockets = new Set<Duplex>()
  let child: ReturnType<typeof Bun.spawn> | undefined
  let server: ReturnType<typeof https.createServer> | undefined
  const close = async () => {
    if (child && child.exitCode === null) child.kill()
    if (child) await child.exited
    for (const socket of sockets) socket.destroy()
    try {
      if (server?.listening)
        await new Promise<void>((resolve, reject) => server!.close((error) => (error ? reject(error) : resolve())))
    } finally {
      await rm(directory, { recursive: true })
    }
  }
  try {
    // Ephemeral, deliberately fake loopback-only self-signed test CA/server.
    // Trust is added only to the source-loaded private Agent, never SSL globals.
    child = Bun.spawn(
      [
        "openssl",
        "req",
        "-x509",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:P-256",
        "-nodes",
        "-config",
        "/dev/null",
        "-subj",
        "/CN=ARC0030-FAKE-LOOPBACK-ONLY",
        "-days",
        "1",
        "-addext",
        "subjectAltName=IP:127.0.0.1",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-keyout",
        join(directory, "fake.key"),
        "-out",
        join(directory, "fake.crt"),
      ],
      { cwd: directory, stdout: "ignore", stderr: "ignore" },
    )
    if ((await child.exited) !== 0) throw new Error("fixture certificate generation failed")
    const ca = await readFile(join(directory, "fake.crt"), "utf8")
    let connections = 0
    let hits = 0
    server = https.createServer(
      { key: await readFile(join(directory, "fake.key")), cert: ca, minVersion: "TLSv1.2" },
      (request, response) => {
        hits++
        request.resume()
        handler(response)
      },
    )
    server.on("connection", (socket) => {
      connections++
      sockets.add(socket)
      socket.once("close", () => sockets.delete(socket))
    })
    server.on("tlsClientError", () => {})
    await new Promise<void>((resolve) => server!.listen(0, "127.0.0.1", resolve))
    const address = server.address()
    if (!address || typeof address === "string") throw new Error("TLS fixture unavailable")
    return { base: `https://127.0.0.1:${address.port}/v1`, ca, hits: () => hits, connections: () => connections, close }
  } catch (error) {
    await close()
    throw error
  }
}

export function grant(
  connection: Awaited<ReturnType<typeof loadReport>>["connection"],
  base: string,
  revoked = new AbortController().signal,
) {
  const authority = {}
  connection.verifiedSelections.set(authority, {
    base,
    model: "fixture",
    key: "fixture-not-a-real-key",
    revoked,
    descriptor: {},
    adapterBuild: {},
    sdkBuild: {},
    runtimeBuild: {},
    credential: {},
    provenance: {},
    currentHostBinding: {},
  })
  return connection.issue(authority)
}

describe("report transport wire dialect", () => {
  test("impossible UTF-16 lengths reject before scalar/byte scans or encoding", async () => {
    const { transport } = await loadReport(false, {
      transport: (source) =>
        source
          .replace("  scalar(value)", '  throw new Error("unexpected scalar scan")')
          .replaceAll("Buffer.byteLength(", '(() => { throw new Error("unexpected byte scan") })( '),
    })
    for (const reject of [
      () => transport.text("x".repeat(65537)),
      () => transport.endpoint("x".repeat(2049)),
      () => transport.body(" ".repeat(524289), {}),
    ])
      expect(reject).toThrow("report rejected")
    const regular = await loadReport()
    expect(() => regular.transport.text("\u03bb".repeat(32768))).not.toThrow()
    expect(() => regular.transport.text("\u03bb".repeat(32769))).toThrow()
  })

  test("delimiter floods stop at the frame cap without building a frame array", async () => {
    const { transport } = await loadReport()
    const valid = wire("x")
    expect(() => transport.entity(Buffer.from(":\n\n".repeat(4093) + valid))).not.toThrow()
    expect(() => transport.entity(Buffer.from(":\n\n".repeat(4094) + valid))).toThrow()
    expect(() => transport.entity(Buffer.from("\n\n".repeat(524288)))).toThrow()
    const bounded = transport.frames(Buffer.from(":\n\n".repeat(100000)))
    let observed = 0
    for (let n = 0; n < 4096; n++) if (!bounded.next().done) observed++
    expect(observed).toBe(4096)
    expect(() => bounded.next()).toThrow()
  })

  test("LF/CRLF raw frame boundaries include separators, before any normalization", async () => {
    const { transport } = await loadReport()
    for (const ending of ["\n", "\r\n"]) {
      const exact = ":" + "x".repeat(524288 - 1 - ending.length * 2) + ending + ending
      expect(Buffer.byteLength(exact)).toBe(524288)
      expect(() => transport.entity(Buffer.from(exact + wire("x")))).not.toThrow()
      expect(() => transport.entity(Buffer.from(":" + exact + wire("x")))).toThrow()
      const multiline = ":x" + ending
      const lines = Math.floor((524288 - ending.length) / Buffer.byteLength(multiline))
      const padding = 524288 - ending.length - lines * Buffer.byteLength(multiline)
      const frame = multiline.repeat(lines - 1) + ":x" + "x".repeat(padding) + ending + ending
      expect(Buffer.byteLength(frame)).toBe(524288)
      expect(() => transport.entity(Buffer.from(frame + wire("x")))).not.toThrow()
      expect(() => transport.entity(Buffer.from(":" + frame + wire("x")))).toThrow()
    }
    expect(() => transport.entity(Buffer.from(":x\r\n".repeat(140000) + "\r\n" + wire("x")))).toThrow()
  })
  test("complete no-DONE stream and optional DONE, exact final text, zero usage", async () => {
    const { transport } = await loadReport()
    expect(() => transport.entity(Buffer.from(wire()))).not.toThrow()
    expect(() => transport.entity(Buffer.from(wire("x", true)))).not.toThrow()
  })

  test("strict decoded keys, numeric tokens, scalars and depth", async () => {
    const { transport } = await loadReport()
    for (const source of [
      '{"x":1,"\\u0078":2}',
      '{"x":-0}',
      '{"x":1e0}',
      '{"x":1.0}',
      '{"x":9007199254740992}',
      '{"x":"\\ud800"}',
      "[".repeat(17) + "0" + "]".repeat(17),
      JSON.stringify(Object.fromEntries(Array.from({ length: 33 }, (_, i) => [i, 0]))),
    ]) {
      expect(() => transport.json(source)).toThrow()
    }
    expect(transport.json('{"x":"\u03bb"}')).toEqual({ x: "\u03bb" })
  })

  test("closed envelopes, terminal grammar, UTF-8 and late tails", async () => {
    const { transport } = await loadReport()
    const valid = wire("x")
    for (const value of [
      valid + "data: {}\n\n",
      valid.slice(0, -1),
      valid + "data: [DONE]\n\ndata: [DONE]\n\n",
      valid.replace("data:", "event:"),
      valid.replace("data:", ": comment\ndata:"),
      valid.replace("data:", "id: a\ndata:"),
      valid.replaceAll("\n", "\r"),
      valid.replace('"stop"', '"length"'),
      valid.replace('"stop"', '"content_filter"'),
      valid.replace('"index":0', '"index":1'),
      valid.replace('"reasoning_tokens":0', '"accepted_prediction_tokens":0'),
      valid.replace('"reasoning_tokens":0', '"rejected_prediction_tokens":0'),
      valid.replace('"cached_tokens":0', '"cached_tokens":1'),
      valid.replace('"total_tokens":0', '"total_tokens":1'),
      wire(""),
      wire("\u0000"),
      wire("x".repeat(65537)),
      "\ufeff" + valid,
      valid + ":" + "x".repeat(524288) + "\n\n",
      ": x\n\n".repeat(4097) + valid,
    ])
      expect(() => transport.entity(Buffer.from(value))).toThrow()
    for (const extra of [
      "tool_calls",
      "function_call",
      "approval",
      "denial",
      "reasoning",
      "reasoning_content",
      "action",
      "extra_content",
      "unknown",
    ]) {
      expect(() =>
        transport.entity(Buffer.from(valid.replace('"role":"assistant"', `"role":"assistant","${extra}":null`))),
      ).toThrow()
    }
    expect(() => transport.entity(Buffer.concat([Buffer.from(valid), Buffer.from([0xc3])]))).toThrow()
    expect(() => transport.entity(Buffer.from(wire("x").replaceAll("\n", "\r\n")))).not.toThrow()
  })

  test("production endpoint is HTTPS-only and canonical, preserving base paths", async () => {
    const { transport } = await loadReport(false)
    expect(transport.endpoint("https://example.invalid/api/v1")).toBe("https://example.invalid/api/v1/chat/completions")
    for (const url of [
      "http://example.invalid",
      "https://example.invalid/",
      "https://user@example.invalid",
      "https://example.invalid?x",
      "https://example.invalid/#x",
      "https://example.invalid/a/../b",
      "https://example.invalid/%61",
      "https://EXAMPLE.invalid",
    ])
      expect(() => transport.endpoint(url)).toThrow()
  })
})

describe("actual HTTPS/private-Agent composition through the selected SDK", () => {
  test("fixture-CA trusted TLS succeeds with the actual HTTPS request and exact no-DONE bytes", async () => {
    const server = await tlsFixture((res) => {
      res.writeHead(200, { "content-type": "text/event-stream" })
      res.end(wire("TLS \u03bb\n"))
    })
    try {
      const { connection, transport } = await loadReport(false, {
        transport: (source) => source.replace("new Agent({", `new Agent({ ca: ${JSON.stringify(server.ca)},`),
      })
      const token = grant(connection, server.base)
      const result = await connection.reportBytes(token, "untrusted report")
      expect(result.status).toBe("success")
      expect(Buffer.from(result.bytes ?? []).toString()).toBe("TLS \u03bb\n")
      expect(transport.sends()).toBe(1)
      expect(server.hits()).toBe(1)
      expect(server.connections()).toBe(1)
      expect(await connection.reportBytes(token, "again")).toEqual({ status: "failed" })
      expect(transport.sends()).toBe(1)
    } finally {
      await server.close()
    }
  })

  test("unchanged production TLS rejects the untrusted self-signed certificate, without an HTTP send or retry", async () => {
    const server = await tlsFixture((res) => res.end(wire()))
    try {
      const { connection, transport } = await loadReport(false)
      const token = grant(connection, server.base)
      expect(await connection.reportBytes(token, "report")).toEqual({ status: "failed" })
      expect(transport.sends()).toBe(1)
      expect(server.connections()).toBe(1)
      expect(server.hits()).toBe(0)
      expect(await connection.reportBytes(token, "again")).toEqual({ status: "failed" })
      expect(transport.sends()).toBe(1)
    } finally {
      await server.close()
    }
  })

  for (const mode of ["cancel", "header-timeout", "execution-timeout", "unconfirmed-stop"]) {
    test(`stalled TLS response: ${mode}, one request, no bytes`, async () => {
      let received!: () => void
      const server = await tlsFixture((res) => {
        if (mode !== "header-timeout") {
          res.writeHead(200, { "content-type": "text/event-stream" })
          res.write("data: ")
        }
        received()
      })
      try {
        const { connection, transport } = await loadReport(false, {
          transport: (source) => {
            const trusted = source.replace("new Agent({", `new Agent({ ca: ${JSON.stringify(server.ca)},`)
            if (mode === "header-timeout") return trusted.replace("Math.min(10000,", "Math.min(100,")
            if (mode === "execution-timeout") {
              return (
                "const testBodyReady: Promise<void>[] = [];\n" +
                trusted
                  .replace(
                    "let settled = true",
                    `let settled = true
                  let testBodyBytes = 0
                  let testReadResolve!: () => void
                  testBodyReady.push(new Promise<void>((resolve) => { testReadResolve = resolve }))`,
                  )
                  .replace(
                    "length += chunk.length",
                    "length += chunk.length; testBodyBytes = length; testReadResolve()",
                  )
                  .replace(
                    "settled: () => settled && socketClosed,",
                    `settled: () => settled && socketClosed,
                  testObservation: () => ({ requestClosed: settled, socketClosed, bodyBytes: testBodyBytes }),`,
                  ) +
                "\nexport { testBodyReady };"
              )
            }
            // Only withhold settlement observation, not request/socket destruction.
            return mode === "unconfirmed-stop"
              ? trusted.replace("settled: () => settled && socketClosed", "settled: () => false")
              : trusted
          },
          connection: (source) =>
            mode === "execution-timeout"
              ? "const testSettlements: unknown[] = [];\n" +
                source.replace("performance.now() + 60000", "performance.now() + 250").replace(
                  "const settled = work.size === 0 && (!transport || transport.settled())",
                  `$&
                testSettlements.push({ pending: work.size, transport: transport?.testObservation(),
                  settled, aborted: controller.signal.aborted, expired: performance.now() >= deadline })`,
                ) +
                "\nexport { testSettlements };"
              : source.replace("performance.now() + 1000", "performance.now() + 50"),
        })
        for (let attempt = 0; attempt < (mode === "execution-timeout" ? 10 : 1); attempt++) {
          const ready = new Promise<void>((resolve) => {
            received = resolve
          })
          const sends = transport.sends()
          const hits = server.hits()
          const connections = server.connections()
          const observations = connection.testSettlements?.length
          const revoke = new AbortController()
          const token = grant(connection, server.base, revoke.signal)
          const running = connection.reportBytes(token, "report")
          const endedBeforeReady = running.then(() => {
            throw new Error("request ended before fixture readiness")
          })
          await Promise.race([ready, endedBeforeReady])
          if (mode === "execution-timeout") {
            const bodyReady = transport.testBodyReady.at(-1)
            expect(bodyReady).toBeInstanceOf(Promise)
            await Promise.race([bodyReady, endedBeforeReady])
          }
          if (mode !== "header-timeout" && mode !== "execution-timeout") revoke.abort()
          const result = await running
          if (mode === "execution-timeout") {
            expect(connection.testSettlements.length).toBe(observations + 1)
            const observed = connection.testSettlements.at(-1)
            expect(observed.aborted).toBe(true)
            expect(observed.expired).toBe(true)
            expect(observed.transport.bodyBytes).toBeGreaterThan(0)
            // A deadline does not by itself imply unknown: inspect the actual
            // SDK-work count and request/socket close flags at the terminal check.
            const confirmed =
              observed.pending === 0 && observed.transport.requestClosed && observed.transport.socketClosed
            expect(observed.settled).toBe(confirmed)
            expect(result).toEqual({ status: confirmed ? "failed" : "unknown" })
          } else expect(result).toEqual({ status: mode === "unconfirmed-stop" ? "unknown" : "failed" })
          expect(transport.sends() - sends).toBe(1)
          expect(server.hits() - hits).toBe(1)
          expect(server.connections() - connections).toBe(1)
          expect(await connection.reportBytes(token, "again")).toEqual({ status: "failed" })
          expect(transport.sends() - sends).toBe(1)
        }
      } finally {
        await server.close()
      }
    })
  }
})

describe("report transport one-send HTTP composition", () => {
  test("URL, options, body and authorization are bound before send; rejection spends permit", async () => {
    const { transport } = await loadReport()
    const server = await fixture((res) => {
      res.writeHead(200, { "content-type": "text/event-stream" })
      res.end(wire())
    })
    try {
      const binding = { base: server.base, model: "fixture", key: "fixture-not-a-real-key", report: "report" }
      const source = JSON.stringify({
        model: "fixture",
        max_tokens: 4096,
        messages: [
          { role: "system", content: transport.reportSystem },
          { role: "user", content: "report" },
        ],
        stream: true,
        stream_options: { include_usage: true },
      })
      const init = {
        method: "POST",
        headers: {
          authorization: "Bearer fixture-not-a-real-key",
          "content-type": "application/json",
          "user-agent": "fixture",
        },
        body: source,
        signal: new AbortController().signal,
      }
      for (const [url, options] of [
        [server.base + "/wrong", init],
        [server.base + "/chat/completions", { ...init, redirect: "follow" }],
        [server.base + "/chat/completions", { ...init, method: "GET" }],
        [server.base + "/chat/completions", { ...init, headers: { ...init.headers, authorization: "Bearer wrong" } }],
        [server.base + "/chat/completions", { ...init, headers: { ...init.headers, "x-custom": "bad" } }],
        [server.base + "/chat/completions", { ...init, body: source.replace('"model":"fixture"', '"model":"wrong"') }],
        [
          server.base + "/chat/completions",
          { ...init, body: source.replace('"max_tokens":4096', '"max_tokens":4097') },
        ],
        [
          server.base + "/chat/completions",
          { ...init, body: source.replace('"stream":true', '"tools":[],"stream":true') },
        ],
        [server.base + "/chat/completions", { ...init, body: source + " ".repeat(524288) }],
      ]) {
        let failures = 0
        const instance = transport.reportTransport(
          binding,
          new AbortController().signal,
          performance.now() + 60000,
          () => failures++,
        )
        try {
          await expect(instance.fetch(url, options)).rejects.toThrow()
          await expect(instance.fetch(server.base + "/chat/completions", init)).rejects.toThrow()
          expect(failures).toBeGreaterThan(0)
          expect(instance.settled()).toBe(true)
        } finally {
          instance.stop()
          instance.dispose()
        }
      }
      expect(server.hits()).toBe(0)
    } finally {
      await server.close()
    }
  })

  test("header deadline terminates a stalled response without retry", async () => {
    const { connection } = await loadReport(true, {
      transport: (source) => source.replace("Math.min(10000,", "Math.min(30,"),
    })
    const server = await fixture(() => {})
    try {
      expect(await connection.reportBytes(grant(connection, server.base), "report")).toEqual({ status: "failed" })
      expect(server.hits()).toBe(1)
    } finally {
      await server.close()
    }
  })

  for (const status of [301, 302, 303, 307, 308, 401, 429, 500, 503]) {
    test(`status ${status} never retries or follows`, async () => {
      const target = await fixture((response) => response.end(wire()))
      const source = await fixture((response) => {
        response.writeHead(status, { location: target.base, "retry-after": "0" })
        response.end("x".repeat(9000))
      })
      try {
        const { connection } = await loadReport()
        const token = grant(connection, source.base)
        const result = await connection.reportBytes(token, "report")
        expect(result.status).not.toBe("success")
        expect(await connection.reportBytes(token, "report")).toEqual({ status: "failed" })
        expect(source.hits()).toBe(1)
        expect(target.hits()).toBe(0)
      } finally {
        await source.close()
        await target.close()
      }
    })
  }

  test("oversize entity, compression, trailers, malformed tail and reset fail", async () => {
    for (const handler of [
      (res: ServerResponse) => {
        res.writeHead(200, { "content-type": "text/event-stream" })
        res.end("x".repeat(1048577))
      },
      (res: ServerResponse) => {
        res.writeHead(200, { "content-type": "text/event-stream", "content-encoding": "gzip" })
        res.end(wire())
      },
      (res: ServerResponse) => {
        res.writeHead(200, { "content-type": "text/event-stream", trailer: "x-tail" })
        res.addTrailers({ "x-tail": "bad" })
        res.end(wire())
      },
      (res: ServerResponse) => {
        res.writeHead(200, { "content-type": "text/event-stream" })
        res.end(wire() + "data: {}\n\n")
      },
      (res: ServerResponse) => {
        res.destroy()
      },
    ]) {
      const server = await fixture(handler)
      try {
        const { connection } = await loadReport()
        expect((await connection.reportBytes(grant(connection, server.base), "report")).status).not.toBe("success")
        expect(server.hits()).toBe(1)
      } finally {
        await server.close()
      }
    }
  })

  test("individual, occurrence, duplicate and parser-level header bounds reject", async () => {
    for (const headers of [
      { "x-long": "x".repeat(4097) },
      Object.fromEntries(Array.from({ length: 65 }, (_, i) => [`x-${i}`, "x"])),
      { "x-duplicate": ["a", "b"] },
      { "x-parser": "x".repeat(16385) },
    ]) {
      const server = await fixture((res) => {
        res.writeHead(200, { "content-type": "text/event-stream", ...headers })
        res.end(wire())
      })
      try {
        const { connection } = await loadReport()
        expect((await connection.reportBytes(grant(connection, server.base), "report")).status).not.toBe("success")
        expect(server.hits()).toBe(1)
      } finally {
        await server.close()
      }
    }
  })
})
