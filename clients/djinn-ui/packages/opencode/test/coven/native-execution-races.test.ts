import { expect, test } from "bun:test"
import fs from "node:fs/promises"
import os from "node:os"
import path from "node:path"
import type { PluginInput } from "@opencode-ai/plugin"
import type { ExecutionSnapshot } from "../../src/coven/native-event-reporter"
import { createNativeEventAdapter } from "../../src/plugin/native-event-adapter"
import type { NativeStatusSnapshot } from "../../src/plugin/native-status-snapshot"
import samples from "./fixtures/native-execution-v2.json"

type Sample = Awaited<ReturnType<NativeStatusSnapshot>>

async function fixture(read?: (id: string, sample: Sample) => Promise<Sample>) {
  const directory = await fs.mkdtemp(path.join(os.tmpdir(), "execution-races-"))
  const states = new Map<string, ExecutionSnapshot>()
  const reads: string[] = []
  const validations: string[] = []
  let notify: ((id: string) => void) | undefined
  const snapshot: NativeStatusSnapshot = async (id) => {
    reads.push(id)
    if (id === "blocker") return
    const execution = states.get(id)!
    const sample = {
      info: { id, directory },
      status: { type: execution.activity },
      execution,
      current: () => {
        validations.push(id)
        return states.get(id) === execution
      },
    }
    return read ? read(id, sample) : sample
  }
  snapshot.subscribe = (listener) => {
    notify = listener
    return () => {
      notify = undefined
    }
  }
  const adapter = createNativeEventAdapter(
    { directory } as PluginInput,
    {
      KITSUNE_INTEGRATION_REPORT_COMMAND: JSON.stringify([
        process.execPath,
        path.join(import.meta.dir, "fixtures/status-reporter.mjs"),
        directory,
      ]),
    },
    () => 0,
    snapshot,
  )
  const receipts = async (): Promise<Record<string, unknown>[]> =>
    (await fs.readFile(path.join(directory, "receipts"), "utf8").catch(() => ""))
      .trim()
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line).input)
  return {
    directory,
    states,
    reads,
    validations,
    receipts,
    emit(id: string) {
      notify?.(id)
    },
    async block() {
      adapter.event({ type: "session.created", properties: { info: { id: "blocker", directory } } })
      await until(async () => (await receipts()).some((frame) => frame.session_id === "blocker"))
    },
    async release() {
      await fs.writeFile(path.join(directory, "release"), "")
    },
    async [Symbol.asyncDispose]() {
      await adapter.dispose()
      await fs.rm(directory, { recursive: true, force: true })
    },
  }
}

async function until(ready: () => boolean | Promise<boolean>) {
  const end = performance.now() + 10_000
  while (performance.now() < end) {
    if (await ready()) return
    await Bun.sleep(5)
  }
  throw new Error("native execution race fixture did not reach its barrier")
}

const running = (): ExecutionSnapshot => ({
  activity: "busy",
  operation: samples[0].operation as ExecutionSnapshot["operation"],
  pending: [],
})

test("interleaved root B lifecycle does not invalidate root A's in-flight native read", async () => {
  const entered = Promise.withResolvers<void>()
  const release = Promise.withResolvers<void>()
  await using f = await fixture(async (id, sample) => {
    if (id === "a") {
      entered.resolve()
      await release.promise
    }
    return sample
  })
  f.states.set("a", running())
  f.states.set("b", running())
  f.emit("a")
  await entered.promise
  f.emit("b")
  release.resolve()
  await until(async () => (await f.receipts()).length === 2)
  expect((await f.receipts()).map((frame) => frame.session_id)).toEqual(["a", "b"])
  expect(f.reads).toEqual(["a", "b"])
})

for (const change of ["settlement", "wait resolution"] as const) {
  test(`queued native ${change} invalidation resamples A without losing interleaved B`, async () => {
    await using f = await fixture()
    await f.block()
    const before = running()
    if (change === "wait resolution")
      before.pending = [
        {
          kind: "permission",
          request_id: "per_wait",
          occurrence_id: "55555555-5555-4555-8555-555555555555",
        },
      ]
    f.states.set("a", before)
    f.states.set("b", running())
    f.emit("a")
    // Two native-current checks establish that the frame reached reporter enqueue.
    await until(() => f.validations.filter((id) => id === "a").length >= 2)
    const after: ExecutionSnapshot =
      change === "settlement"
        ? {
            activity: "idle",
            operation: { ...before.operation!, state: "succeeded", reason: "response_completed", age_ms: 10 },
            pending: [],
          }
        : { ...before, pending: [] }
    // Native owners can change before their deferred bus callback reaches the adapter.
    f.states.set("a", after)
    f.emit("b")
    await until(() => f.validations.filter((id) => id === "b").length >= 2)
    await f.release()
    await until(async () => (await f.receipts()).length === 3)
    const frames = (await f.receipts()).filter((frame) => frame.event === "session.execution")
    expect(frames.map((frame) => frame.session_id).sort()).toEqual(["a", "b"])
    expect(frames.find((frame) => frame.session_id === "a")).toMatchObject(after)
    expect(f.reads.filter((id) => id === "a")).toHaveLength(2)
  })
}

test("same-root lifecycle changes during a read coalesce to the latest settlement", async () => {
  const entered = Promise.withResolvers<void>()
  const release = Promise.withResolvers<void>()
  let gated = true
  await using f = await fixture(async (id, sample) => {
    if (id === "a" && gated) {
      gated = false
      entered.resolve()
      await release.promise
    }
    return sample
  })
  f.states.set("a", running())
  f.emit("a")
  await entered.promise
  const after: ExecutionSnapshot = {
    activity: "idle",
    operation: {
      ...running().operation!,
      state: "succeeded",
      reason: "response_completed",
      age_ms: 10,
    },
    pending: [],
  }
  f.states.set("a", after)
  f.emit("a")
  release.resolve()
  await until(async () => (await f.receipts()).length === 1)
  expect((await f.receipts())[0]).toMatchObject(after)
  expect(f.reads).toEqual(["a", "a"])
})

for (const failure of ["unavailable", "throws", "inconsistent"] as const) {
  test(`native ${failure} reads do not create an unbounded dirty retry loop`, async () => {
    await using f = await fixture(async (id, sample) => {
      if (id !== "a") return sample
      if (failure === "unavailable") return
      if (failure === "throws") throw new Error("native read unavailable")
      return { ...sample!, current: () => false }
    })
    f.states.set("a", running())
    f.states.set("b", running())
    f.emit("a")
    await until(() => f.reads.filter((id) => id === "a").length === (failure === "inconsistent" ? 2 : 1))
    f.emit("b")
    await until(async () => (await f.receipts()).length === 1)
    expect((await f.receipts())[0].session_id).toBe("b")
    expect(f.reads.filter((id) => id === "a")).toHaveLength(failure === "inconsistent" ? 2 : 1)
  })
}
