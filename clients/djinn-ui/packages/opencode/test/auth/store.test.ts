import { afterEach, beforeEach, describe, expect, test } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import { LayerNode } from "@opencode-ai/core/effect/layer-node"
import { Global } from "@opencode-ai/core/global"
import { Effect } from "effect"
import { Auth } from "../../src/auth"
import {
  authPath,
  canonicalProvider,
  FILE_LIMIT,
  LEGACY_IMPORTED,
  REFRESH_INFLIGHT,
  withAuthLock,
} from "../../src/auth/store"

const layer = LayerNode.compile(Auth.node)
const run = <A>(body: (auth: Auth.Interface) => Effect.Effect<A, Auth.AuthError>) =>
  Effect.runPromise(
    Effect.gen(function* () {
      const auth = yield* Auth.Service
      return yield* body(auth)
    }).pipe(Effect.provide(layer)),
  )
const legacy = path.join(Global.Path.data, "auth.json")
const api = { type: "api", key: "fixture-secret" } as const
const override = process.env.OPENCODE_AUTH_CONTENT

beforeEach(async () => {
  delete process.env.OPENCODE_AUTH_CONTENT
  await fs.mkdir(path.dirname(authPath()), { recursive: true })
  await fs.mkdir(path.dirname(legacy), { recursive: true })
  await fs.rm(authPath(), { force: true })
  await fs.rm(legacy, { force: true })
})

afterEach(async () => {
  await fs.rm(authPath(), { force: true })
  await fs.rm(legacy, { force: true })
  if (override === undefined) delete process.env.OPENCODE_AUTH_CONTENT
  else process.env.OPENCODE_AUTH_CONTENT = override
})

describe("canonical auth store", () => {
  const aliases = ["copilot", "github-copilot", "copilot/", "github-copilot///"]

  for (const canonical of aliases) {
    for (const legacyID of aliases) {
      test(`Copilot migration respects ${canonical} against legacy ${legacyID}`, async () => {
        await fs.writeFile(legacy, JSON.stringify({ [legacyID]: { type: "api", key: "legacy" } }))
        for (const value of [api, { type: "oauth", refresh: 123 }, null]) {
          await fs.writeFile(authPath(), JSON.stringify({ [canonical]: value }))
          const raw = await withAuthLock((store) => store.read())
          expect(raw[canonical]).toEqual(value)
          expect(Object.keys(raw).filter((key) => canonicalProvider(key) === "github-copilot")).toEqual([canonical])
          expect(raw[LEGACY_IMPORTED]).toEqual(["github-copilot"])
          if (value === api) {
            expect(await run((auth) => auth.get(legacyID))).toEqual(api)
            expect(await run((auth) => auth.all())).toEqual({ "github-copilot": api })
          } else {
            await expect(run((auth) => auth.get(legacyID))).rejects.toThrow("Invalid credential")
            expect(await run((auth) => auth.all())).toEqual({})
          }
        }
        await fs.writeFile(authPath(), JSON.stringify({ [LEGACY_IMPORTED]: [canonical] }))
        const raw = await withAuthLock((store) => store.read())
        expect(Object.keys(raw).some((key) => canonicalProvider(key) === "github-copilot")).toBe(false)
        expect(await run((auth) => auth.get(legacyID))).toBeUndefined()
      })
    }

    test(`Copilot set/remove ${canonical} updates the whole alias family`, async () => {
      await fs.writeFile(legacy, JSON.stringify({ copilot: { type: "api", key: "legacy" } }))
      await fs.writeFile(authPath(), JSON.stringify(Object.fromEntries(aliases.map((key) => [key, api]))))
      await run((auth) => auth.set(canonical, { type: "api", key: "replacement" }))
      let raw = await withAuthLock((store) => store.read())
      expect(Object.keys(raw).filter((key) => canonicalProvider(key) === "github-copilot")).toEqual(["github-copilot"])
      expect(raw["github-copilot"]).toEqual({ type: "api", key: "replacement" })
      await run((auth) => auth.remove(canonical))
      raw = await withAuthLock((store) => store.read())
      expect(Object.keys(raw).some((key) => canonicalProvider(key) === "github-copilot")).toBe(false)
      expect(raw[LEGACY_IMPORTED]).toEqual(["github-copilot"])
    })
  }

  test("missing Copilot aliases migrate under one canonical identity", async () => {
    for (const alias of aliases) {
      await fs.rm(authPath(), { force: true })
      await fs.writeFile(legacy, JSON.stringify({ [alias]: api }))
      expect((await withAuthLock((store) => store.read()))["github-copilot"]).toEqual(api)
      expect(await run((auth) => auth.get(alias))).toEqual(api)
    }
  })

  test("competing legacy aliases preserve preferred identity regardless of insertion order", async () => {
    for (const ids of [
      ["copilot", "github-copilot"],
      ["github-copilot", "copilot"],
      ["openai/", "openai"],
    ]) {
      for (const preferred of [api, null]) {
        await fs.rm(authPath(), { force: true })
        await fs.writeFile(
          legacy,
          JSON.stringify(
            Object.fromEntries(
              ids.map((id) => [
                id,
                id.endsWith("/") || id === "copilot" ? { type: "api", key: "other-account" } : preferred,
              ]),
            ),
          ),
        )
        const raw = await withAuthLock((store) => store.read())
        const id = canonicalProvider(ids[0]!)
        if (preferred === null) expect(raw[id]).toBeUndefined()
        else expect(raw[id]).toEqual(preferred)
      }
    }
  })

  test("requested malformed credentials fail closed; normalized reads preserve unknown raw data", async () => {
    const original = { "openai///": { type: "oauth", access: "fixture-secret" }, "anthropic/": api, future: ["raw"] }
    await fs.writeFile(authPath(), JSON.stringify(original))
    await fs.writeFile(legacy, JSON.stringify({ openai: api }))
    await expect(run((auth) => auth.get("openai"))).rejects.toThrow("Invalid credential")
    await expect(run((auth) => auth.get("openai/"))).rejects.toThrow("Invalid credential")
    expect(await run((auth) => auth.get("missing"))).toBeUndefined()
    expect(await run((auth) => auth.get("anthropic///"))).toEqual(api)
    expect(await run((auth) => auth.all())).toEqual({ anthropic: api })
    const raw = await withAuthLock((store) => store.read())
    expect(raw["openai///"]).toEqual(original["openai///"])
    expect(raw.future).toEqual(original.future)
    // A malformed preferred spelling cannot fall through to a valid alias.
    await fs.rm(legacy)
    await withAuthLock((store) => store.write({ copilot: api, "github-copilot": null }))
    await expect(run((auth) => auth.get("copilot"))).rejects.toThrow("Invalid credential")
    expect(await run((auth) => auth.all())).toEqual({})
  })

  test("inline auth loads without FFI on an unsupported platform", async () => {
    const source = `
      Object.defineProperty(process, "platform", {value:"freebsd"});
      const { Auth } = await import(${JSON.stringify(path.resolve(import.meta.dir, "../../src/auth/index.ts"))});
      const { Effect } = await import("effect");
      const { LayerNode } = await import("@opencode-ai/core/effect/layer-node");
      const value = await Effect.runPromise(Effect.gen(function* () {
        const auth = yield* Auth.Service;
        return yield* auth.get("openai/");
      }).pipe(Effect.provide(LayerNode.compile(Auth.node))));
      if (value?.key !== "fixture-secret") throw new Error("override was not read");
      const { withAuthLock } = await import(${JSON.stringify(path.resolve(import.meta.dir, "../../src/auth/store.ts"))});
      try { await withAuthLock(async () => {}); process.exit(2) }
      catch (error) { if(error.message !== "Secure auth locking is unsupported on this platform") throw error }
    `
    const child = Bun.spawn([process.execPath, "-e", source], {
      env: { ...process.env, OPENCODE_AUTH_CONTENT: JSON.stringify({ openai: api }) },
      stdout: "ignore",
      stderr: "pipe",
    })
    try {
      const error = await new Response(child.stderr).text()
      expect({ code: await child.exited, error }).toEqual({ code: 0, error: "" })
    } finally {
      child.kill()
      await child.exited
    }
  }, 30_000)

  test("imports missing supported providers only, preserves raw fields, and never changes legacy", async () => {
    const original = JSON.stringify({ openai: api, anthropic: api, invalid: { type: "oauth" } })
    await fs.writeFile(legacy, original)
    await fs.writeFile(
      authPath(),
      JSON.stringify({
        openai: { type: "api", key: "canonical" },
        extra: { future: true },
        [REFRESH_INFLIGHT]: "hash",
      }),
    )
    const all = await run((auth) => auth.all())
    expect(all.openai).toEqual({ type: "api", key: "canonical" })
    expect(all.anthropic).toEqual(api)
    expect(all.invalid).toBeUndefined()
    const raw = await withAuthLock((store) => store.read())
    expect(raw.extra).toEqual({ future: true })
    expect(raw[REFRESH_INFLIGHT]).toBe("hash")
    expect(await fs.readFile(legacy, "utf8")).toBe(original)
    await run((auth) => auth.remove("anthropic"))
    expect((await run((auth) => auth.all())).anthropic).toBeUndefined()
    expect((await withAuthLock((store) => store.read()))[LEGACY_IMPORTED]).toContain("anthropic")
  })

  test("removal before legacy appears is remembered; new providers can still migrate", async () => {
    await run((auth) => auth.remove("openai/"))
    await fs.writeFile(legacy, JSON.stringify({ openai: api, anthropic: api }))
    const all = await run((auth) => auth.all())
    expect(all.openai).toBeUndefined()
    expect(all.anthropic).toEqual(api)
  })

  test("malformed canonical data fails closed without exposing or overwriting it", async () => {
    const original = '{"openai":"fixture-secret"'
    await fs.writeFile(authPath(), original)
    await fs.writeFile(legacy, JSON.stringify({ openai: api }))
    await expect(run((auth) => auth.set("other", { type: "api", key: "new" }))).rejects.toThrow(
      "Could not access auth data",
    )
    expect(await fs.readFile(authPath(), "utf8")).toBe(original)
    await expect(withAuthLock((store) => store.read())).rejects.toThrow("Invalid auth store JSON")
  })

  test("live external replacements are visible and login clears refresh uncertainty", async () => {
    await withAuthLock((store) => store.write({ openai: api, [REFRESH_INFLIGHT]: "hash", unrelated: [1, 2] }))
    expect((await run((auth) => auth.get("openai")))?.type).toBe("api")
    await run((auth) => auth.set("openai", { type: "api", key: "replacement" }))
    const raw = await withAuthLock((store) => store.read())
    expect(raw[REFRESH_INFLIGHT]).toBeUndefined()
    expect(raw.unrelated).toEqual([1, 2])
    await withAuthLock((store) => store.write({ ...raw, openai: { type: "api", key: "external" } }))
    expect(await run((auth) => auth.get("openai"))).toEqual({ type: "api", key: "external" })
    expect((await fs.stat(authPath())).mode & 0o777).toBe(0o600)
    expect((await fs.stat(authPath() + ".lock")).mode & 0o777).toBe(0o600)
    expect((await fs.stat(path.dirname(authPath()))).mode & 0o777).toBe(0o700)
  })

  test("explicit override is validated and never persisted", async () => {
    process.env.OPENCODE_AUTH_CONTENT = JSON.stringify({ openai: api, overrideOnly: api })
    expect(await run((auth) => auth.get("openai"))).toEqual(api)
    await run((auth) => auth.set("openai", { type: "api", key: "new" }))
    expect(await run((auth) => auth.get("openai"))).toEqual(api)
    expect((await withAuthLock((store) => store.read())).openai).toEqual({ type: "api", key: "new" })
    expect((await withAuthLock((store) => store.read())).overrideOnly).toBeUndefined()
    process.env.OPENCODE_AUTH_CONTENT = "fixture-secret"
    await expect(run((auth) => auth.all())).rejects.toThrow("Could not access auth data")
    await run((auth) => auth.set("anthropic", api))
    await run((auth) => auth.remove("openai"))
    delete process.env.OPENCODE_AUTH_CONTENT
    expect(await run((auth) => auth.get("anthropic"))).toEqual(api)
    expect(await run((auth) => auth.get("openai"))).toBeUndefined()
  })

  test("rejects symlinks, oversized files, and invalid root shapes", async () => {
    await fs.writeFile(legacy, JSON.stringify({ openai: api }))
    await fs.symlink(legacy, authPath())
    await expect(withAuthLock((store) => store.read())).rejects.toThrow()
    await fs.rm(authPath())
    await fs.writeFile(authPath(), " ".repeat(FILE_LIMIT + 1))
    await expect(withAuthLock((store) => store.read())).rejects.toThrow("at most 1 MiB")
    await fs.writeFile(authPath(), "[]")
    await expect(withAuthLock((store) => store.read())).rejects.toThrow("Invalid auth store JSON")
  })

  test("failed callbacks release the lock and failed writes leave the prior store intact", async () => {
    await withAuthLock((store) => store.write({ openai: api }))
    await expect(
      withAuthLock(async (store) => {
        await store.write({ oversized: "x".repeat(FILE_LIMIT) })
      }),
    ).rejects.toThrow("exceeds 1 MiB")
    expect((await withAuthLock((store) => store.read())).openai).toEqual(api)
    await expect(
      withAuthLock(async () => {
        throw new Error("fixture")
      }),
    ).rejects.toThrow("fixture")
    expect((await withAuthLock((store) => store.read())).openai).toEqual(api)
  })

  test("concurrent processes preserve each other's updates", async () => {
    const source = `import { withAuthLock } from ${JSON.stringify(path.resolve(import.meta.dir, "../../src/auth/store.ts"))};
      await withAuthLock(async store => { const raw = await store.read(); await Bun.sleep(75); raw[process.argv[1]] = {type:"api",key:"fixture"}; await store.write(raw) })`
    const children = ["first", "second", "third"].map((key) =>
      Bun.spawn([process.execPath, "-e", source, key], { env: { ...process.env }, stdout: "ignore", stderr: "pipe" }),
    )
    try {
      expect(await Promise.all(children.map((child) => child.exited))).toEqual([0, 0, 0])
      const raw = await withAuthLock((store) => store.read())
      expect(Object.keys(raw).sort()).toEqual(["first", "second", "third"])
    } finally {
      for (const child of children) child.kill()
      await Promise.all(children.map((child) => child.exited))
    }
  }, 30_000)

  test("independent libc flock has a bounded wait and process death releases it", async () => {
    await withAuthLock(async () => {})
    const child = Bun.spawn(
      [
        process.execPath,
        "-e",
        `
      import {openSync} from "node:fs";
      import {dlopen,FFIType} from "bun:ffi";
      const lib=dlopen(process.platform === "darwin" ? "/usr/lib/libSystem.B.dylib" : "libc.so.6",{flock:{args:[FFIType.i32,FFIType.i32],returns:FFIType.i32}});
      if(lib.symbols.flock(openSync(process.argv[1],"r+"),2|4)!==0) process.exit(1);
      console.log("locked"); setInterval(()=>{},1000);
    `,
        authPath() + ".lock",
      ],
      { env: { ...process.env }, stdout: "pipe", stderr: "pipe" },
    )
    try {
      const reader = child.stdout.getReader()
      const ready = await reader.read()
      reader.releaseLock()
      expect(new TextDecoder().decode(ready.value)).toContain("locked")
      const start = performance.now()
      await expect(withAuthLock(async () => {})).rejects.toThrow("Timed out waiting for auth store lock")
      expect(performance.now() - start).toBeGreaterThanOrEqual(25_000)
      child.kill("SIGKILL")
      await child.exited
      await withAuthLock(async () => {})
    } finally {
      child.kill()
      await child.exited
    }
  }, 35_000)
})
