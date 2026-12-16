import { expect, test } from "bun:test"
import { randomUUID } from "node:crypto"
import path from "node:path"
import fs from "node:fs/promises"
import os from "node:os"
import { Deferred, Effect, Fiber, Layer } from "effect"
import { LayerNode } from "@opencode-ai/core/effect/layer-node"
import { CrossSpawnSpawner } from "@opencode-ai/core/cross-spawn-spawner"
import { SessionProjector } from "@opencode-ai/core/session/projector"
import { PermissionV1 } from "@opencode-ai/core/v1/permission"
import { SessionV1 } from "@opencode-ai/core/v1/session"
import { ModelV2 } from "@opencode-ai/core/model"
import { ProviderV2 } from "@opencode-ai/core/provider"
import type { PluginInput } from "@opencode-ai/plugin"
import { RunLifecycle } from "../../src/session/run-lifecycle"
import { MessageID, SessionID } from "../../src/session/schema"
import { SessionRunState } from "../../src/session/run-state"
import { EventV2Bridge } from "../../src/event-v2-bridge"
import { Session } from "../../src/session/session"
import { SessionStatus } from "../../src/session/status"
import { Permission } from "../../src/permission"
import { Question } from "../../src/question"
import { makeNativeExecutionSnapshot } from "../../src/plugin/native-status-snapshot"
import { createNativeEventAdapter } from "../../src/plugin/native-event-adapter"
import { createNativeEventReporter } from "../../src/coven/native-event-reporter"
import { InstanceRef } from "../../src/effect/instance-ref"
import { RuntimeFlags } from "../../src/effect/runtime-flags"
import { Config } from "../../src/config/config"
import { Plugin } from "../../src/plugin/index"
import { attachmentReporter } from "../../src/coven/attachment-registry"
import { pollWithTimeout, testEffect } from "../lib/effect"
import samples from "./fixtures/native-execution-v2.json"

function owner(order = 1): RunLifecycle.Event {
  return {
    directory: "/native",
    projectID: "project",
    instanceID: randomUUID(),
    sessionID: SessionID.make("ses_arc0059"),
    runID: randomUUID(),
    order,
    kind: "response",
    phase: "owned",
  }
}

test("native settlement age is immutable, bounded, fenced by new work and expires at 30s", () => {
  let time = 0
  const lifecycle = RunLifecycle.make(() => time)
  const first = owner()
  lifecycle.publish(first)
  const running = lifecycle.observation(first)!
  expect(running.age_ms).toBe(0)
  lifecycle.publish({ ...first, phase: "settled", outcome: "completed" })
  expect(running.current()).toBe(false)
  time = 20_000
  const terminal = lifecycle.observation(first)!
  expect(terminal.age_ms).toBe(20_000)
  lifecycle.publish({ ...first, phase: "settled", outcome: "completed" })
  lifecycle.publish(first)
  expect(lifecycle.observation(first)!.age_ms).toBe(20_000)
  expect(lifecycle.observation(first)!.event.phase).toBe("settled")
  const next = { ...first, runID: randomUUID(), order: 2 }
  lifecycle.publish(next)
  expect(terminal.current()).toBe(false)
  lifecycle.publish({ ...first, phase: "settled", outcome: "failed" })
  expect(lifecycle.observation(first)!.event).toBe(next)
  lifecycle.publish({ ...next, phase: "settled", outcome: "cancelled" })
  time = 49_999
  expect(lifecycle.observation(first)!.age_ms).toBe(29_999)
  time = 50_000
  expect(lifecycle.observation(first)).toBeUndefined()
})

test("native settlement capacity fails closed without evicting current evidence", () => {
  const lifecycle = RunLifecycle.make(() => 0)
  const first = owner()
  for (let i = 0; i < 257; i++) {
    const event = { ...first, sessionID: SessionID.make(`ses_${i}`), runID: randomUUID(), order: i + 1 }
    lifecycle.publish(event)
    lifecycle.publish({ ...event, phase: "settled", outcome: "completed" })
  }
  expect(lifecycle.observation({ ...first, sessionID: "ses_0" })).toBeDefined()
  expect(lifecycle.observation({ ...first, sessionID: "ses_256" })).toBeUndefined()
})

const it = testEffect(
  LayerNode.compile(
    LayerNode.group([
      Session.node,
      SessionProjector.node,
      SessionStatus.node,
      CrossSpawnSpawner.node,
      RunLifecycle.node,
      Permission.node,
      Question.node,
      SessionRunState.node,
      EventV2Bridge.node,
    ]),
  ),
)

it.instance("a newer native shell supersedes response success before busy/v2 reporting and settles neutral", () =>
  Effect.gen(function* () {
    const sessions = yield* Session.Service
    const runs = yield* SessionRunState.Service
    const lifecycle = yield* RunLifecycle.Service
    const events = yield* EventV2Bridge.Service
    const ctx = yield* InstanceRef
    const root = yield* sessions.create({})
    const message: SessionV1.WithParts = {
      info: {
        id: MessageID.ascending(),
        sessionID: root.id,
        role: "assistant",
        parentID: MessageID.ascending(),
        modelID: ModelV2.ID.make("test"),
        providerID: ProviderV2.ID.make("test"),
        mode: "default",
        agent: "default",
        path: { cwd: ctx!.directory, root: ctx!.directory },
        cost: 0,
        tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
        time: { created: 1, completed: 2 },
        finish: "stop",
      },
      parts: [],
    }
    const owned: RunLifecycle.Event[] = []
    const off = lifecycle.subscribe((event) => {
      if (event.phase === "owned") owned.push(event)
    })
    yield* Effect.addFinalizer(() => Effect.sync(off))
    yield* runs.ensureRunning(root.id, Effect.succeed(message), Effect.succeed(message))
    const snapshot = yield* makeNativeExecutionSnapshot
    const response = yield* Effect.promise(() => snapshot(root.id))
    expect(response?.execution?.operation?.state).toBe("succeeded")
    const output = path.join(ctx!.directory, "receipts")
    const adapter = createNativeEventAdapter(
      { directory: ctx!.directory } as PluginInput,
      {
        KITSUNE_INTEGRATION_REPORT_COMMAND: JSON.stringify([
          process.execPath,
          path.join(import.meta.dir, "../plugin/fixtures/native-reporter.mjs"),
          output,
          "ok",
          "literal",
        ]),
      },
      () => 0,
      snapshot,
    )
    yield* Effect.addFinalizer(() => Effect.promise(() => adapter.dispose()))
    const stop = yield* events.listen((event) =>
      Effect.sync(() => {
        if (event.location?.directory === ctx!.directory) adapter.event({ type: event.type, properties: event.data })
      }),
    )
    yield* Effect.addFinalizer(() => stop)
    yield* Effect.promise(() =>
      attachmentReporter(ctx!.directory)!.observeStatus!(root.id, new AbortController().signal, () => true),
    )
    yield* Effect.promise(() => waitFor(output, 1))
    const ready = yield* Deferred.make<void>()
    const done = yield* Deferred.make<SessionV1.WithParts>()
    const shell = yield* runs
      .startShell(
        root.id,
        Effect.succeed(message),
        Deferred.succeed(ready, undefined).pipe(Effect.andThen(Deferred.await(done))),
      )
      .pipe(Effect.forkChild)
    yield* Deferred.await(ready)
    expect(response?.current?.()).toBe(false)
    expect(owned[1]).toMatchObject({ kind: "shell", instanceID: owned[0].instanceID, order: owned[0].order + 1 })
    expect(lifecycle.current(owned[1])).toBeUndefined()
    const reported = (state: string) =>
      pollWithTimeout(
        Effect.promise(async () => {
          const frames = (await fs.readFile(output, "utf8").catch(() => ""))
            .trim()
            .split("\n")
            .filter(Boolean)
            .map(
              (line) =>
                JSON.parse(line).input as {
                  event: string
                  activity?: string
                  status?: string
                  operation?: { run_id: string; state: string }
                },
            )
          return frames.some(
            (frame) =>
              frame.event === "session.execution" &&
              frame.operation?.run_id === owned[1].runID &&
              frame.operation.state === state,
          )
            ? frames
            : undefined
        }),
        `native shell ${state} was not reported`,
      )
    const busy = yield* reported("running")
    const busyIndex = busy.findIndex((frame) => frame.event === "session.status" && frame.status === "busy")
    expect(busyIndex).toBeGreaterThanOrEqual(0)
    expect(
      busy
        .slice(busyIndex)
        .filter((frame) => frame.event === "session.execution")
        .map((frame) => frame.operation?.state),
    ).not.toContain("succeeded")
    yield* Deferred.succeed(done, message)
    yield* Fiber.join(shell)
    yield* reported("abandoned")
    expect((yield* Effect.promise(() => snapshot(root.id)))?.execution?.operation).toMatchObject({
      instance_id: owned[1].instanceID,
      run_id: owned[1].runID,
      order: owned[1].order,
      state: "abandoned",
      reason: "run_abandoned",
    })
    lifecycle.publish({ ...owned[0], phase: "settled", outcome: "completed" })
    expect(lifecycle.observation(owned[1])?.event.runID).toBe(owned[1].runID)
  }),
)

it.instance("native pending generation remains current when a different root's wait resolves", () =>
  Effect.gen(function* () {
    const sessions = yield* Session.Service
    const permission = yield* Permission.Service
    const roots = [yield* sessions.create({}), yield* sessions.create({})]
    const fibers = []
    for (const [index, root] of roots.entries())
      fibers.push(
        yield* permission
          .ask({
            id: PermissionV1.ID.make(`per_root_${index}`),
            sessionID: root.id,
            permission: "edit",
            patterns: ["file"],
            always: [],
            metadata: {},
            ruleset: [],
          })
          .pipe(Effect.forkChild),
      )
    yield* pollWithTimeout(
      permission.list().pipe(Effect.map((list) => (list.length === 2 ? true : undefined))),
      "two waits missing",
    )
    const snapshot = yield* makeNativeExecutionSnapshot
    const first = yield* Effect.promise(() => snapshot(roots[0].id))
    const second = yield* Effect.promise(() => snapshot(roots[1].id))
    yield* permission.reply({ requestID: PermissionV1.ID.make("per_root_1"), reply: "once" })
    expect(first?.current?.()).toBe(true)
    expect(second?.current?.()).toBe(false)
    yield* Effect.forEach(fibers, (fiber) => Fiber.interrupt(fiber), { discard: true })
  }),
)

for (const [outcome, finish, state, reason] of [
  ["completed", "stop", "succeeded", "response_completed"],
  ["completed", "length", "failed", "response_truncated"],
  ["failed", "stop", "failed", "run_failed"],
  ["failed", "length", "failed", "response_truncated"],
  ["cancelled", "length", "cancelled", "run_cancelled"],
  ["abandoned", "length", "abandoned", "run_abandoned"],
  [undefined, undefined, "abandoned", "run_abandoned"],
] as const) {
  it.instance(`native ${outcome}/${finish} produces ${state}/${reason}`, () =>
    Effect.gen(function* () {
      const sessions = yield* Session.Service
      const lifecycle = yield* RunLifecycle.Service
      const root = yield* sessions.create({})
      const ctx = yield* InstanceRef
      const snapshot = yield* makeNativeExecutionSnapshot
      const event = { ...owner(), directory: ctx!.directory, sessionID: root.id }
      lifecycle.publish(event)
      expect((yield* Effect.promise(() => snapshot(root.id)))?.execution?.operation).toMatchObject({
        state: "running",
        reason: "run_started",
        age_ms: 0,
      })
      lifecycle.publish({ ...event, phase: "settled", outcome, finish })
      const sample = yield* Effect.promise(() => snapshot(root.id))
      expect(sample?.execution?.operation).toMatchObject({
        instance_id: event.instanceID,
        run_id: event.runID,
        order: 1,
        state,
        reason,
      })
      expect(sample?.execution?.pending).toEqual([])
      expect(sample?.current?.()).toBe(true)
      const statuses = yield* SessionStatus.Service
      yield* statuses.set(root.id, { type: "busy" })
      expect(sample?.current?.()).toBe(false)
      lifecycle.publish({ ...event, runID: randomUUID(), order: 2 })
      expect(sample?.current?.()).toBe(false)
    }),
  )
}

it.instance(
  "fresh native mixed waits retain occurrences, resolve atomically, and reused permission IDs get new occurrences",
  () =>
    Effect.gen(function* () {
      const sessions = yield* Session.Service
      const permission = yield* Permission.Service
      const question = yield* Question.Service
      const root = yield* sessions.create({})
      let time = 0
      const clocked = RunLifecycle.make(() => time)
      const snapshot = yield* makeNativeExecutionSnapshot.pipe(Effect.provideService(RunLifecycle.Service, clocked))
      const request = {
        id: PermissionV1.ID.make("per_reused"),
        sessionID: root.id,
        permission: "edit",
        patterns: ["secret-path"],
        always: [],
        metadata: { secret: "never report" },
        ruleset: [],
      }
      const first = yield* permission.ask(request).pipe(Effect.forkChild)
      const second = yield* question
        .ask({ sessionID: root.id, questions: [{ header: "private", question: "private prompt", options: [] }] })
        .pipe(Effect.forkChild)
      yield* pollWithTimeout(
        Effect.gen(function* () {
          return (yield* permission.list()).length === 1 && (yield* question.list()).length === 1 ? true : undefined
        }),
        "native waits not registered",
      )
      const sample = yield* Effect.promise(() => snapshot(root.id))
      expect(sample?.execution?.pending.map((entry) => entry.kind).sort()).toEqual(["permission", "question"])
      expect(JSON.stringify(sample?.execution)).not.toMatch(/private|secret/)
      expect((yield* Effect.promise(() => snapshot(root.id)))?.execution?.pending).toEqual(sample?.execution?.pending)
      time = 31_000
      expect((yield* Effect.promise(() => snapshot(root.id)))?.execution?.pending).toEqual(sample?.execution?.pending)
      yield* permission.reply({ requestID: request.id, reply: "once" })
      yield* Fiber.join(first)
      expect(sample?.current?.()).toBe(false)
      expect((yield* Effect.promise(() => snapshot(root.id)))?.execution?.pending).toHaveLength(1)
      yield* Fiber.interrupt(second)
      expect((yield* Effect.promise(() => snapshot(root.id)))?.execution?.pending).toEqual([])
      const reused = yield* permission.ask(request).pipe(Effect.forkChild)
      yield* pollWithTimeout(
        permission.list().pipe(Effect.map((list) => (list.length ? true : undefined))),
        "reused wait missing",
      )
      expect((yield* Effect.promise(() => snapshot(root.id)))?.execution?.pending[0].occurrence_id).not.toBe(
        sample?.execution?.pending.find((entry) => entry.kind === "permission")?.occurrence_id,
      )
      yield* Fiber.interrupt(reused)
    }),
)

it.instance("native pending reads support 128 entries, preserve the web default, and fail closed on overflow", () =>
  Effect.gen(function* () {
    const sessions = yield* Session.Service
    const permission = yield* Permission.Service
    const root = yield* sessions.create({})
    const snapshot = yield* makeNativeExecutionSnapshot
    const fibers = []
    for (let i = 0; i < 129; i++) {
      fibers.push(
        yield* permission
          .ask({
            id: PermissionV1.ID.make(`per_${i}`),
            sessionID: root.id,
            permission: "edit",
            patterns: ["file"],
            always: [],
            metadata: {},
            ruleset: [],
          })
          .pipe(Effect.forkChild),
      )
      if (i !== 127 && i !== 128) continue
      yield* pollWithTimeout(
        permission.list().pipe(Effect.map((list) => (list.length === i + 1 ? true : undefined))),
        "wait capacity not reached",
      )
      if (i === 127) {
        expect((yield* permission.attention(root.id)).value.complete).toBe(false)
        expect((yield* Effect.promise(() => snapshot(root.id)))?.execution?.pending).toHaveLength(128)
      }
      if (i === 128) expect(yield* Effect.promise(() => snapshot(root.id))).toBeUndefined()
    }
    yield* Effect.forEach(fibers, (fiber) => Fiber.interrupt(fiber), { discard: true })
    expect((yield* Effect.promise(() => snapshot(root.id)))?.execution?.pending).toEqual([])
  }),
)

it.instance("native read failure and inconsistent pending generations never synthesize an empty snapshot", () =>
  Effect.gen(function* () {
    const sessions = yield* Session.Service
    const permission = yield* Permission.Service
    const root = yield* sessions.create({})
    const failed = yield* makeNativeExecutionSnapshot.pipe(
      Effect.provideService(Permission.Service, {
        ...permission,
        attention: () => Effect.die("native read unavailable"),
      }),
    )
    expect(
      yield* Effect.promise(() =>
        failed(root.id).then(
          () => false,
          () => true,
        ),
      ),
    ).toBe(true)
    const inconsistent = yield* makeNativeExecutionSnapshot.pipe(
      Effect.provideService(Permission.Service, {
        ...permission,
        attention: () =>
          Effect.succeed({ value: { requests: [], complete: true, omitted_count: 0 }, current: () => false }),
      }),
    )
    expect(yield* Effect.promise(() => inconsistent(root.id))).toBeUndefined()
  }),
)

test("actual v2 reporter emits the shared closed producer fixture and shares its v1 sequence allocator", async () => {
  const directory = await fs.mkdtemp(path.join(os.tmpdir(), "execution-wire-"))
  const output = path.join(directory, "receipts")
  const reporter = createNativeEventReporter(
    {
      KITSUNE_INTEGRATION_REPORT_COMMAND: JSON.stringify([
        process.execPath,
        path.join(import.meta.dir, "../plugin/fixtures/native-reporter.mjs"),
        output,
        "ok",
        "literal",
      ]),
    },
    () => 0,
  )
  try {
    reporter.registerMetadata("ses_arc0059", { id: "ses_arc0059" })
    const base = samples[0] as Parameters<typeof reporter.execution>[1]
    for (const operation of [
      { ...base.operation!, order: Number.MAX_SAFE_INTEGER + 1 },
      { ...base.operation!, state: "paused" },
      { ...base.operation!, reason: "response_completed" },
      { ...base.operation!, age_ms: 30_001 },
      { ...base.operation!, run_id: "NOT-A-UUID" },
    ])
      reporter.execution("ses_arc0059", { ...base, operation } as Parameters<typeof reporter.execution>[1])
    const wait = samples[2].pending[0]
    reporter.execution("ses_arc0059", { ...base, pending: [wait, wait] } as Parameters<typeof reporter.execution>[1])
    reporter.execution("ses_arc0059", {
      ...base,
      pending: Array.from({ length: 129 }, (_, i) => ({ ...wait, request_id: `per_${i}` })),
    } as Parameters<typeof reporter.execution>[1])
    for (const sample of samples)
      reporter.execution(sample.session_id, sample as Parameters<typeof reporter.execution>[1])
    reporter.event({ type: "session.status", properties: { sessionID: "ses_arc0059", status: "idle" } })
    const receipts = await waitFor(output, 5)
    expect(receipts.slice(0, 4).map((frame) => ({ ...frame, instance_id: samples[0].instance_id }))).toEqual(samples)
    expect(receipts[4]).toMatchObject({ contract: "djinn.native-events.v1", sequence: 5 })
    reporter.execution("ses_arc0059", base)
    reporter.event({ type: "session.deleted", properties: { info: { id: "ses_arc0059" } } })
    const deleted = await waitFor(output, 6)
    expect(deleted[5]).toMatchObject({ event: "session.deleted", sequence: 7 })
  } finally {
    await reporter.dispose()
    await fs.rm(directory, { recursive: true, force: true })
  }
})

async function waitFor(output: string, count: number): Promise<Record<string, unknown>[]> {
  const end = performance.now() + 10_000
  while (performance.now() < end) {
    const lines = (await fs.readFile(output, "utf8").catch(() => "")).trim().split("\n").filter(Boolean)
    if (lines.length >= count) return lines.map((line) => JSON.parse(line).input)
    await Bun.sleep(10)
  }
  throw new Error(`missing ${count} reporter receipts`)
}

testEffect(
  LayerNode.compile(
    LayerNode.group([Plugin.node, Session.node, SessionProjector.node, RunLifecycle.node, CrossSpawnSpawner.node]),
    [
      [Config.node, Layer.mock(Config.Service, { get: () => Effect.succeed({}) })],
      [RuntimeFlags.node, RuntimeFlags.layer({ pure: true })],
    ],
  ),
).instance("actual Plugin InstanceState wiring captures lifecycle services and the owning directory", () =>
  Effect.gen(function* () {
    const plugins = yield* Plugin.Service
    const sessions = yield* Session.Service
    const lifecycle = yield* RunLifecycle.Service
    const ctx = yield* InstanceRef
    const root = yield* sessions.create({})
    const output = path.join(ctx!.directory, "receipts")
    const env = {
      KITSUNE_AGENT_MANAGEMENT: "external",
      KITSUNE_INTEGRATION_REPORT_COMMAND: JSON.stringify([
        process.execPath,
        path.join(import.meta.dir, "../plugin/fixtures/native-reporter.mjs"),
        output,
        "ok",
        "literal",
      ]),
    }
    const saved = Object.fromEntries(Object.keys(env).map((key) => [key, process.env[key]]))
    Object.assign(process.env, env)
    yield* plugins.init().pipe(
      Effect.ensuring(
        Effect.sync(() => {
          for (const [key, value] of Object.entries(saved)) {
            if (value === undefined) delete process.env[key]
            else process.env[key] = value
          }
        }),
      ),
    )
    expect(attachmentReporter(ctx!.directory)).toBeDefined()
    const event = { ...owner(), directory: ctx!.directory, sessionID: root.id }
    // Publish outside an Effect fiber, as the native runner callback does.
    yield* Effect.promise(
      () =>
        new Promise<void>((resolve) =>
          setImmediate(() => {
            lifecycle.publish(event)
            lifecycle.publish({ ...event, phase: "settled", outcome: "completed", finish: "length" })
            resolve()
          }),
        ),
    )
    const reports = yield* Effect.promise(() => waitFor(output, 1))
    expect(reports.at(-1)).toMatchObject({
      session_id: root.id,
      event: "session.execution",
      operation: { run_id: event.runID, state: "failed", reason: "response_truncated" },
    })
  }),
)

it.instance("lifecycle callbacks trigger live v2 snapshots without selection and unsubscribe on disposal", () =>
  Effect.gen(function* () {
    const sessions = yield* Session.Service
    const lifecycle = yield* RunLifecycle.Service
    const ctx = yield* InstanceRef
    const root = yield* sessions.create({})
    const snapshot = yield* makeNativeExecutionSnapshot
    const output = path.join(ctx!.directory, "receipts")
    const adapter = createNativeEventAdapter(
      { directory: ctx!.directory } as PluginInput,
      {
        KITSUNE_INTEGRATION_REPORT_COMMAND: JSON.stringify([
          process.execPath,
          path.join(import.meta.dir, "../plugin/fixtures/native-reporter.mjs"),
          output,
          "ok",
          "literal",
        ]),
      },
      undefined,
      snapshot,
    )
    yield* Effect.addFinalizer(() => Effect.promise(() => adapter.dispose()))
    const event = { ...owner(), directory: ctx!.directory, sessionID: root.id }
    lifecycle.publish(event)
    const first = yield* Effect.promise(() => waitFor(output, 1))
    expect(first[0]).toMatchObject({ event: "session.execution", operation: { state: "running", run_id: event.runID } })
    lifecycle.publish({ ...event, phase: "settled", outcome: "completed", finish: "length" })
    const second = yield* Effect.promise(() => waitFor(output, 2))
    expect(second[1]).toMatchObject({
      operation: { state: "failed", reason: "response_truncated", run_id: event.runID },
    })
    const next = { ...event, runID: randomUUID(), order: 2 }
    lifecycle.publish(next)
    lifecycle.publish({ ...next, phase: "settled", outcome: "completed", finish: "stop" })
    const third = yield* Effect.promise(() => waitFor(output, 3))
    expect(third[2]).toMatchObject({ operation: { state: "succeeded", run_id: next.runID, order: 2 } })
    // Generic errors and synthetic pause-looking events carry no execution authority.
    adapter.event({ type: "session.error", properties: { sessionID: root.id, error: "private" } })
    adapter.event({ type: "session.paused", properties: { sessionID: root.id } })
    yield* Effect.promise(() => adapter.dispose())
    lifecycle.publish({ ...event, runID: randomUUID(), order: 3 })
    expect((yield* Effect.promise(() => fs.readFile(output, "utf8"))).trim().split("\n")).toHaveLength(3)
  }),
)
