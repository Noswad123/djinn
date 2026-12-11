import { afterEach, beforeEach, expect, test } from "bun:test"
import fs from "node:fs/promises"
import os from "node:os"
import path from "node:path"
import { createHash } from "node:crypto"
import { Effect } from "effect"
import { LayerNode } from "@opencode-ai/core/effect/layer-node"
import { Auth, OAUTH_DUMMY_KEY } from "../../auth"
import { createOpenAI } from "@ai-sdk/openai"
import { authPath, LEGACY_IMPORTED, REFRESH_INFLIGHT, withAuthLock } from "../../auth/store"
import { CodexAuthPlugin } from "./codex"
import { fetchWithOAuth, isExpiredToken, refreshOAuth, type OAuthCredential } from "./codex-auth"

const originalData = process.env.XDG_DATA_HOME
const originalOverride = process.env.OPENCODE_AUTH_CONTENT
const layer = LayerNode.compile(Auth.node)
const getAuth = () =>
  Effect.runPromise(Effect.flatMap(Auth.Service, (auth) => auth.get("openai")).pipe(Effect.provide(layer)))
const old: OAuthCredential = {
  type: "oauth",
  access: "old-access",
  refresh: "old-refresh",
  expires: 0,
  accountId: "old-account",
}
const fresh = () => ({ ...old, access: "fresh-access", refresh: "fresh-refresh", expires: Date.now() + 3600_000 })
let directory: string
const servers: ReturnType<typeof Bun.serve>[] = []
const hooks: Awaited<ReturnType<typeof CodexAuthPlugin>>[] = []

beforeEach(async () => {
  directory = await fs.mkdtemp(path.join(os.tmpdir(), "codex-auth-"))
  process.env.XDG_DATA_HOME = directory
  delete process.env.OPENCODE_AUTH_CONTENT
})

afterEach(async () => {
  for (const hook of hooks.splice(0)) await hook.dispose?.()
  for (const server of servers.splice(0)) await server.stop(true)
  if (originalData === undefined) delete process.env.XDG_DATA_HOME
  else process.env.XDG_DATA_HOME = originalData
  if (originalOverride === undefined) delete process.env.OPENCODE_AUTH_CONTENT
  else process.env.OPENCODE_AUTH_CONTENT = originalOverride
  if (directory) await fs.rm(directory, { recursive: true, force: true })
})

function serve(handler: (request: Request) => Response | Promise<Response>) {
  const server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: handler })
  servers.push(server)
  return server.url.origin
}

async function seed(credential = old, extra: Record<string, unknown> = {}) {
  await withAuthLock((store) => store.write({ openai: credential, [LEGACY_IMPORTED]: ["openai"], ...extra }))
}

async function pluginFetch(origin: string, websocket = false) {
  const hook = await CodexAuthPlugin({} as never, {
    issuer: origin,
    codexApiEndpoint: `${origin}/responses`,
    experimentalWebSockets: websocket,
  })
  hooks.push(hook)
  const options = await hook.auth!.loader!(getAuth as never, {} as never)
  return options.fetch as typeof fetch
}

test.each([null, 42, "", "not-a-refresh-hash"])("malformed refresh marker %j fails closed", async (marker) => {
  await seed(old, { [REFRESH_INFLIGHT]: marker })
  let exchanges = 0
  await expect(
    refreshOAuth(old, async () => {
      exchanges++
      return fresh()
    }),
  ).rejects.toThrow("djinn auth login")
  expect(exchanges).toBe(0)
  expect((await withAuthLock((store) => store.read()))[REFRESH_INFLIGHT]).toBe(marker)
})

test.each(["api", "oauth"] as const)(
  "same SDK client live-resolves %s through API, OAuth, and removal",
  async (initial) => {
    await withAuthLock((store) =>
      store.write({
        openai: initial === "api" ? { type: "api", key: "key-A" } : fresh(),
        [LEGACY_IMPORTED]: ["openai"],
      }),
    )
    const seen: Array<{ path: string; authorization: string | null; account: string | null }> = []
    const origin = serve((request) => {
      seen.push({
        path: new URL(request.url).pathname,
        authorization: request.headers.get("authorization"),
        account: request.headers.get("chatgpt-account-id"),
      })
      return new Response("data: [DONE]\n\n", { headers: { "content-type": "text/event-stream" } })
    })
    const hook = await CodexAuthPlugin({} as never, { codexApiEndpoint: `${origin}/codex/responses` })
    hooks.push(hook)
    const loaded = await hook.auth!.loader!(getAuth as never, { options: {} } as never)
    const model = createOpenAI({ baseURL: `${origin}/v1`, ...loaded }).responses("gpt-5.4")
    const request = async () => {
      const response = await model.doStream({ prompt: [{ role: "user", content: [{ type: "text", text: "hello" }] }] })
      await response.stream.cancel()
    }
    await request()
    await withAuthLock((store) => store.write({ openai: { type: "api", key: "key-B" }, [LEGACY_IMPORTED]: ["openai"] }))
    await request()
    await seed({ ...fresh(), accountId: "new-login-account" })
    await request()
    await withAuthLock((store) => store.write({ openai: { type: "api", key: "key-C" }, [LEGACY_IMPORTED]: ["openai"] }))
    await request()
    await withAuthLock((store) => store.write({ [LEGACY_IMPORTED]: ["openai"] }))
    await expect(request()).rejects.toThrow("djinn auth login")
    expect(seen).toEqual([
      initial === "api"
        ? { path: "/v1/responses", authorization: "Bearer key-A", account: null }
        : { path: "/codex/responses", authorization: "Bearer fresh-access", account: "old-account" },
      { path: "/v1/responses", authorization: "Bearer key-B", account: null },
      { path: "/codex/responses", authorization: "Bearer fresh-access", account: "new-login-account" },
      { path: "/v1/responses", authorization: "Bearer key-C", account: null },
    ])
  },
)

test.each(["config", "env", "model"])("explicit %s SDK key is never masked by saved logins", async (source) => {
  await seed(fresh())
  const seen: Array<[string, string | null]> = []
  const origin = serve((request) => {
    seen.push([new URL(request.url).pathname, request.headers.get("authorization")])
    return new Response("data: [DONE]\n\n", { headers: { "content-type": "text/event-stream" } })
  })
  const hook = await CodexAuthPlugin({} as never, { codexApiEndpoint: `${origin}/must-not-use` })
  hooks.push(hook)
  // Provider passes the resolved config/env key; per-model options are applied later by SDK construction.
  const loaded = await hook.auth!.loader!(
    getAuth as never,
    {
      options: source === "model" ? {} : { apiKey: `${source}-override` },
    } as never,
  )
  const model = createOpenAI({
    baseURL: `${origin}/v1`,
    ...loaded,
    ...(source === "model" && { apiKey: "model-override" }),
  }).responses("gpt-5.4")
  for (const credential of [fresh(), { type: "api", key: "saved-key" }, undefined]) {
    await withAuthLock((store) =>
      store.write({ ...(credential && { openai: credential }), [LEGACY_IMPORTED]: ["openai"] }),
    )
    const response = await model.doStream({ prompt: [] })
    await response.stream.cancel()
  }
  expect(seen).toEqual(Array.from({ length: 3 }, () => ["/v1/responses", `Bearer ${source}-override`]))
})

test("refresh uses the normalized provider alias without creating a competing canonical entry", async () => {
  await withAuthLock((store) => store.write({ "openai///": { ...old, future: "keep" }, [LEGACY_IMPORTED]: ["openai"] }))
  const current = await getAuth()
  expect(current).toMatchObject(old)
  await refreshOAuth(old, async () => fresh())
  const data = await withAuthLock((store) => store.read())
  expect(data.openai).toBeUndefined()
  expect(data["openai///"]).toMatchObject({ access: "fresh-access", refresh: "fresh-refresh", future: "keep" })
  expect(data[REFRESH_INFLIGHT]).toBeUndefined()
})

test("actual shared lock coordinates independent processes and preserves raw metadata", async () => {
  await seed(old, { unknown: { future: true }, openai: { ...old, future: "keep" } })
  let exchanges = 0
  const origin = serve(async () => {
    exchanges++
    const raw = await Bun.file(authPath()).json()
    expect(raw[REFRESH_INFLIGHT]).toBe(createHash("sha256").update(old.refresh).digest("hex"))
    await Bun.sleep(60)
    return Response.json(fresh())
  })
  const script = `import { refreshOAuth } from ${JSON.stringify(path.join(import.meta.dir, "codex-auth.ts"))};
    await refreshOAuth(${JSON.stringify(old)}, async () => (await fetch(${JSON.stringify(origin)})).json());`
  const children = [0, 1, 2].map(() =>
    Bun.spawn([process.execPath, "--eval", script], {
      env: { ...process.env },
      stdout: "pipe",
      stderr: "pipe",
    }),
  )
  try {
    const results = await Promise.all(
      children.map(async (child) => ({
        code: await child.exited,
        stderr: await new Response(child.stderr).text(),
      })),
    )
    expect(results).toEqual(results.map(() => ({ code: 0, stderr: "" })))
    expect(exchanges).toBe(1)
    const raw = await withAuthLock((store) => store.read())
    expect(raw.unknown).toEqual({ future: true })
    expect(raw[LEGACY_IMPORTED]).toEqual(["openai"])
    expect(raw[REFRESH_INFLIGHT]).toBeUndefined()
    expect(raw.openai).toMatchObject({ access: "fresh-access", refresh: "fresh-refresh", future: "keep" })
  } finally {
    for (const child of children) if (child.exitCode === null) child.kill()
    await Promise.all(children.map((child) => child.exited))
  }
})

test("uncertain refresh stays marked, blocks another exchange, and newer login recovers", async () => {
  await seed()
  let calls = 0
  const exchange = async () => {
    calls++
    throw new Error("secret-token-network-error")
  }
  await expect(refreshOAuth(old, exchange)).rejects.toThrow("djinn auth login")
  await expect(refreshOAuth(old, exchange)).rejects.toThrow("djinn auth login")
  expect(calls).toBe(1)
  const raw = await withAuthLock((store) => store.read())
  expect(raw[REFRESH_INFLIGHT]).toBe(createHash("sha256").update(old.refresh).digest("hex"))
  const newer = fresh()
  await seed(newer, { [REFRESH_INFLIGHT]: raw[REFRESH_INFLIGHT] })
  expect(await refreshOAuth(old, exchange, true)).toEqual(newer)
  expect((await withAuthLock((store) => store.read()))[REFRESH_INFLIGHT]).toBeUndefined()
  expect(calls).toBe(1)
})

test("loader sees new accounts and removes stale account headers on the next request", async () => {
  await seed(fresh())
  const seen: Array<[string | null, string | null]> = []
  const origin = serve((request) => {
    seen.push([request.headers.get("authorization"), request.headers.get("chatgpt-account-id")])
    return new Response("ok")
  })
  const send = await pluginFetch(origin)
  const init = {
    method: "POST",
    body: "{}",
    headers: { authorization: `Bearer ${OAUTH_DUMMY_KEY}`, "ChatGPT-Account-Id": "stale" },
  }
  await send(`${origin}/v1/responses`, init)
  await seed({ ...fresh(), access: "new-login", accountId: "new-account" })
  await send(`${origin}/v1/responses`, init)
  await seed({ ...fresh(), access: "no-account", accountId: undefined })
  await send(`${origin}/v1/responses`, init)
  expect(seen).toEqual([
    ["Bearer fresh-access", "old-account"],
    ["Bearer new-login", "new-account"],
    ["Bearer no-account", null],
  ])
  expect(init.headers.authorization).toBe(`Bearer ${OAUTH_DUMMY_KEY}`)
})

test("30 second skew refreshes proactively and an expired-token rejection retries only once", async () => {
  await seed({ ...fresh(), expires: Date.now() + 20_000 })
  let refreshes = 0
  let requests = 0
  const origin = serve(async (request) => {
    if (new URL(request.url).pathname === "/oauth/token") {
      refreshes++
      expect(await request.text()).toContain("refresh_token=")
      return Response.json({
        access_token: `access-${refreshes}`,
        refresh_token: `refresh-${refreshes}`,
        expires_in: 3600,
      })
    }
    requests++
    return Response.json({ error: { code: "token_expired" } }, { status: 401 })
  })
  const send = await pluginFetch(origin)
  expect((await send(`${origin}/v1/responses`, { method: "POST", body: "{}" })).status).toBe(401)
  expect(refreshes).toBe(2)
  expect(requests).toBe(2)
})

test("a concurrent new login satisfies rejection without refreshing its token", async () => {
  await seed(fresh())
  let calls = 0
  const origin = serve(async () => {
    calls++
    if (calls === 1) {
      await seed({ ...fresh(), access: "external-login", accountId: "external-account" })
      return Response.json({ error: { code: "token_invalidated" } }, { status: 401 })
    }
    return new Response("ok")
  })
  const send = await pluginFetch(origin)
  expect(await (await send(`${origin}/v1/responses`, { method: "POST", body: "{}" })).text()).toBe("ok")
  expect(calls).toBe(2)
})

test.each([200, 401])(
  "OAuth rejection racing with API login retries the original endpoint once (%i)",
  async (status) => {
    await seed(fresh())
    const seen: Array<[string, string | null, string | null]> = []
    const origin = serve(async (request) => {
      const pathname = new URL(request.url).pathname
      seen.push([pathname, request.headers.get("authorization"), request.headers.get("chatgpt-account-id")])
      if (pathname === "/responses") {
        await withAuthLock((store) =>
          store.write({ openai: { type: "api", key: "new-api-login" }, [LEGACY_IMPORTED]: ["openai"] }),
        )
        return Response.json({ error: { code: "token_expired" } }, { status: 401 })
      }
      if (pathname === "/v1/responses") {
        return Response.json(status === 200 ? { ok: true } : { error: { code: "token_expired" } }, { status })
      }
      throw new Error("Unexpected token exchange or endpoint")
    })
    const send = await pluginFetch(origin)
    const response = await send(`${origin}/v1/responses`, {
      method: "POST",
      body: "{}",
      headers: { authorization: `Bearer ${OAUTH_DUMMY_KEY}`, "chatgpt-account-id": "stale-sdk-account" },
    })
    expect(response.status).toBe(status)
    expect(seen).toEqual([
      ["/responses", "Bearer fresh-access", "old-account"],
      ["/v1/responses", "Bearer new-api-login", null],
    ])
    expect((await withAuthLock((store) => store.read()))[REFRESH_INFLIGHT]).toBeUndefined()
  },
)

test("inline override cannot refresh or modify persistent credentials", async () => {
  await seed()
  const before = await Bun.file(authPath()).text()
  process.env.OPENCODE_AUTH_CONTENT = JSON.stringify({ openai: old })
  const origin = serve(() => {
    throw new Error("must not contact issuer")
  })
  const send = await pluginFetch(origin)
  await expect(send(`${origin}/v1/responses`, { method: "POST", body: "{}" })).rejects.toThrow("djinn auth login")
  expect(await Bun.file(authPath()).text()).toBe(before)
})

test("refresh HTTP errors and malformed replies are secret-safe and never blindly retried", async () => {
  for (const response of [
    () => new Response("secret-raw-body", { status: 400 }),
    () => new Response("secret-malformed-json"),
    () => Response.json({ access_token: "partial-secret" }),
  ]) {
    await seed()
    let calls = 0
    const origin = serve(() => {
      calls++
      return response()
    })
    const send = await pluginFetch(origin)
    for (const attempt of [0, 1]) {
      await expect(send(`${origin}/v1/responses`, { method: "POST", body: "{}" })).rejects.toThrow("djinn auth login")
    }
    expect(calls).toBe(1)
  }
})

test("only bounded explicit JSON token rejections qualify, unrelated responses remain readable", async () => {
  for (const [status, code] of [
    [401, "unauthorized"],
    [401, "insufficient_quota"],
    [401, "model_not_found"],
    [403, "token_expired"],
    [429, "token_expired"],
  ] as const) {
    const response = Response.json({ error: { code } }, { status })
    expect(await isExpiredToken(response)).toBe(false)
    expect((await response.json()).error.code).toBe(code)
  }
  expect(
    await isExpiredToken(
      Response.json({ error: { code: "token_expired" }, padding: "x".repeat(20_000) }, { status: 401 }),
    ),
  ).toBe(false)
  expect(
    await isExpiredToken(
      new Response("data: expired", { status: 200, headers: { "content-type": "text/event-stream" } }),
    ),
  ).toBe(false)
  const stalled = new Response(
    new ReadableStream({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("{"))
      },
    }),
    {
      status: 401,
      headers: { "content-type": "application/json" },
    },
  )
  expect(await isExpiredToken(stalled)).toBe(false)
  void stalled.body?.cancel()
})

test("stream and Request bodies never replay; successful streams are not inspected", async () => {
  let sends = 0
  const refresh = async () => {
    throw new Error("must not refresh")
  }
  for (const request of [
    "http://127.0.0.1/responses",
    new Request("http://127.0.0.1/responses", { method: "POST", body: "{}" }),
  ]) {
    const response = await fetchWithOAuth(
      request,
      { method: "POST", body: new ReadableStream() },
      fresh(),
      refresh,
      async () => {
        sends++
        return Response.json({ error: { code: "token_expired" } }, { status: 401 })
      },
    )
    expect(response.status).toBe(401)
  }
  const stream = new Response("data: output\n\ndata: token_expired\n\n", {
    headers: { "content-type": "text/event-stream" },
  })
  expect(await fetchWithOAuth("http://127.0.0.1/responses", {}, fresh(), refresh, async () => stream)).toBe(stream)
  expect(sends).toBe(2)
})

test("WebSocket pre-output token rejection refreshes once and retries over HTTP", async () => {
  await seed(fresh())
  let upgrades = 0
  let refreshes = 0
  let requests = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request, server) {
      if (request.headers.get("upgrade") === "websocket") {
        upgrades++
        if (server.upgrade(request)) return
      }
      if (new URL(request.url).pathname === "/oauth/token") {
        refreshes++
        return Response.json({ access_token: "rotated", refresh_token: "rotated-refresh", expires_in: 3600 })
      }
      requests++
      expect(request.headers.get("authorization")).toBe("Bearer rotated")
      return new Response("retried")
    },
    websocket: {
      message(socket) {
        socket.send(JSON.stringify({ type: "error", status: 401, error: { code: "token_expired" } }))
      },
    },
  })
  servers.push(server)
  const send = await pluginFetch(server.url.origin, true)
  const response = await send(`${server.url.origin}/v1/responses`, {
    method: "POST",
    body: JSON.stringify({ stream: true, input: "hello" }),
    headers: { "session-id": "session" },
  })
  expect(await response.text()).toBe("retried")
  expect([upgrades, refreshes, requests]).toEqual([1, 1, 1])
})

test("WebSocket account changes use new connections and errors after output never replay", async () => {
  await seed(fresh())
  const accounts: Array<string | null> = []
  let messages = 0
  let http = 0
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request, server) {
      if (request.headers.get("upgrade") === "websocket") {
        accounts.push(request.headers.get("chatgpt-account-id"))
        if (server.upgrade(request)) return
      }
      http++
      return new Response("unexpected HTTP", { status: 500 })
    },
    websocket: {
      message(socket) {
        messages++
        socket.send(JSON.stringify({ type: "response.output_text.delta", delta: "delivered" }))
        socket.send(
          JSON.stringify(
            messages === 1
              ? { type: "error", status: 401, error: { code: "token_expired" } }
              : { type: "response.completed", response: { id: "done" } },
          ),
        )
      },
    },
  })
  servers.push(server)
  const send = await pluginFetch(server.url.origin, true)
  const init = {
    method: "POST",
    body: JSON.stringify({ stream: true, input: "hello" }),
    headers: { "session-id": "same-session" },
  }
  const first = await send(`${server.url.origin}/v1/responses`, init)
  expect(first.status).toBe(200)
  const error = await first.text().then(
    () => undefined,
    (error: unknown) => error,
  )
  expect(error).toBeDefined()
  await Bun.sleep(10)
  await seed({ ...fresh(), accountId: "new-account", access: "new-account-access" })
  expect(await (await send(`${server.url.origin}/v1/responses`, init)).text()).toContain("delivered")
  expect(accounts).toEqual(["old-account", "new-account"])
  expect(messages).toBe(2)
  expect(http).toBe(0)
})

test("refresh has a 20 second deadline and an ambiguous timeout cannot be exchanged again", async () => {
  await seed()
  let calls = 0
  const origin = serve(async () => {
    calls++
    await Bun.sleep(21_000)
    return Response.json({ access_token: "too-late", refresh_token: "too-late", expires_in: 3600 })
  })
  const send = await pluginFetch(origin)
  const started = performance.now()
  await expect(send(`${origin}/v1/responses`, { method: "POST", body: "{}" })).rejects.toThrow("djinn auth login")
  expect(performance.now() - started).toBeLessThan(21_000)
  await expect(send(`${origin}/v1/responses`, { method: "POST", body: "{}" })).rejects.toThrow("djinn auth login")
  expect(calls).toBe(1)
  // Let the loopback handler finish before fixture teardown removes its storage.
  await Bun.sleep(Math.max(0, 21_100 - (performance.now() - started)))
}, 30_000)
