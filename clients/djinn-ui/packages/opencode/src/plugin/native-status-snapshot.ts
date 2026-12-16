import { Effect, Fiber } from "effect"
import { EffectBridge } from "../effect/bridge"
import { InstanceRef, WorkspaceRef } from "../effect/instance-ref"
import { Session } from "../session/session"
import { SessionID } from "../session/schema"
import { SessionStatus } from "../session/status"
import { RunLifecycle } from "../session/run-lifecycle"
import { Permission } from "../permission"
import { Question } from "../question"
import type { ExecutionSnapshot } from "../coven/native-event-reporter"

export type NativeStatusSnapshot = ((
  id: string,
  signal?: AbortSignal,
) => Promise<
  { info: unknown; status: unknown; execution?: ExecutionSnapshot; current?: () => boolean } | undefined
>) & {
  subscribe?: (listener: (id: string) => void) => () => void
}

// Capture the actual local instance, not an SDK endpoint or a sparse status list.
function makeSnapshot(native?: {
  lifecycle: RunLifecycle.Interface
  permissions: Permission.Interface
  questions: Question.Interface
}) {
  return Effect.gen(function* () {
    const bridge = yield* EffectBridge.make()
    const instance = yield* InstanceRef
    const workspace = yield* WorkspaceRef
    const sessions = yield* Session.Service
    const statuses = yield* SessionStatus.Service
    const snapshot: NativeStatusSnapshot = (id, signal) => {
      if (signal?.aborted) return Promise.resolve(undefined)
      const fiber = bridge.fork(
        Effect.gen(function* () {
          if (!instance || workspace !== undefined) return
          const info = yield* sessions.get(SessionID.make(id))
          if (
            info.id !== id ||
            info.directory !== instance.directory ||
            info.workspaceID !== undefined ||
            info.parentID != null
          )
            return
          // get() defines canonical idle; list() deliberately omits idle entries.
          const activity = native ? yield* statuses.snapshot(SessionID.make(id)) : undefined
          const status = activity ? activity.value : yield* statuses.get(SessionID.make(id))
          if (!native) return { info, status }
          const operation = native.lifecycle.observation({ directory: instance.directory, sessionID: id })
          const permission = yield* native.permissions.attention(id, 128)
          const question = yield* native.questions.attention(id, 128)
          if (!permission.value.complete || !question.value.complete) return
          const pending = [...permission.value.requests, ...question.value.requests].map((entry) => ({
            kind: entry.kind,
            request_id: entry.request_id,
            occurrence_id: entry.occurrence_id,
          }))
          if (pending.length > 128) return
          const current = () =>
            activity!.current() &&
            permission.current() &&
            question.current() &&
            (operation
              ? operation.current()
              : !native.lifecycle.observation({ directory: instance.directory, sessionID: id }))
          if (!current()) return
          const shellSettled = operation?.event.kind === "shell" && operation.event.phase === "settled"
          return {
            info,
            status,
            current,
            execution: {
              activity: status.type,
              operation: operation
                ? {
                    instance_id: operation.event.instanceID,
                    run_id: operation.event.runID,
                    order: operation.event.order,
                    state:
                      operation.event.phase === "owned"
                        ? "running"
                        : shellSettled
                          ? "abandoned"
                          : operation.event.outcome === "completed"
                            ? operation.event.finish === "length"
                              ? "failed"
                              : "succeeded"
                            : (operation.event.outcome ?? "abandoned"),
                    reason:
                      operation.event.phase === "owned"
                        ? "run_started"
                        : shellSettled
                          ? "run_abandoned"
                          : operation.event.finish === "length" &&
                              (operation.event.outcome === "completed" || operation.event.outcome === "failed")
                            ? "response_truncated"
                            : operation.event.outcome === "completed"
                              ? "response_completed"
                              : operation.event.outcome === "failed"
                                ? "run_failed"
                                : operation.event.outcome === "cancelled"
                                  ? "run_cancelled"
                                  : "run_abandoned",
                    age_ms: operation.age_ms,
                  }
                : null,
              pending,
            } satisfies ExecutionSnapshot,
          }
        }).pipe(Effect.timeout("1900 millis")),
      )
      const abort = () => {
        Effect.runFork(Fiber.interrupt(fiber))
      }
      signal?.addEventListener("abort", abort, { once: true })
      return Effect.runPromise(Fiber.join(fiber)).finally(() => signal?.removeEventListener("abort", abort))
    }
    if (native)
      snapshot.subscribe = (listener) =>
        native.lifecycle.subscribe((event) => {
          if (
            instance &&
            workspace === undefined &&
            event.directory === instance.directory &&
            event.workspaceID === undefined
          )
            listener(event.sessionID)
        })
    return snapshot
  })
}

// Keep the established activity-only producer available to older internal consumers.
export const makeNativeStatusSnapshot = makeSnapshot()
export const makeNativeExecutionSnapshot = Effect.gen(function* () {
  const lifecycle = yield* RunLifecycle.Service
  const permissions = yield* Permission.Service
  const questions = yield* Question.Service
  return yield* makeSnapshot({ lifecycle, permissions, questions })
})
