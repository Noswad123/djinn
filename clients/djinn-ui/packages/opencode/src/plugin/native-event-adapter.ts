import type { PluginInput } from "@opencode-ai/plugin"
import { createNativeEventReporter, nativeEventType } from "../coven/native-event-reporter"
import { registerAttachmentReporter } from "../coven/attachment-registry"
import { isAbsolute } from "node:path"
import type { NativeStatusSnapshot } from "./native-status-snapshot"

// One lookup and at most 32 live observations; no SDK work during plugin bootstrap.
export function createNativeEventAdapter(
  input: PluginInput,
  env = process.env,
  now = () => performance.now(),
  snapshotStatus?: NativeStatusSnapshot,
) {
  const reporter = createNativeEventReporter(env, now)
  const queue: { event: unknown; time: number }[] = []
  let disposed = false
  let draining = false
  let lookup: { id: string; controller: AbortController } | undefined
  let qualifying = false
  let sampling = false
  let sampledAt = -Infinity
  const generations = new Map<string, { retried: boolean }>()
  const refresh = new Set<string>()
  const controller = new AbortController()
  const unsubscribe = snapshotStatus?.subscribe?.((id) => {
    invalidate(id)
    requestSnapshot(id)
  })

  function invalidate(id: string) {
    if (generations.has(id) || generations.size < 256) generations.set(id, { retried: false })
  }

  function retrySnapshot(id: string) {
    const generation = generations.get(id)
    if (!generation || generation.retried) return
    generation.retried = true
    requestSnapshot(id)
  }

  function requestSnapshot(id: string) {
    if (disposed || !snapshotStatus?.subscribe || refresh.size >= 32) return
    refresh.add(id)
    void drainSnapshots()
  }

  async function drainSnapshots() {
    if (disposed || sampling || draining || queue.length) return
    const id = refresh.values().next().value
    if (!id) return
    refresh.delete(id)
    await sample(id, controller.signal, () => true)
  }

  async function sample(id: string, signal: AbortSignal, current: () => boolean) {
    if (!snapshotStatus || disposed || sampling || draining || queue.length || signal.aborted || !current()) return
    if (!generations.has(id)) invalidate(id)
    const stamp = generations.get(id)
    if (!stamp) return
    const observed = now()
    sampling = true
    let nativeCurrent = () => true
    // The worker aborts its lookup signal after a successful read as cleanup.
    // Queued evidence is fenced by selection/native generation, not that signal.
    const valid = () => {
      if (disposed || !current()) return false
      if (generations.get(id) === stamp && nativeCurrent()) return true
      // One dirty retry per native generation, never a retry of an unavailable read.
      retrySnapshot(id)
      return false
    }
    try {
      const result = await snapshotStatus(id, signal)
      const age = now() - observed
      if (signal.aborted || !valid() || !Number.isFinite(age) || age < 0 || age >= 1900 || !result) return
      nativeCurrent = result.current ?? nativeCurrent
      if (!valid()) return
      const info = result.info as { directory?: unknown; workspaceID?: unknown; parentID?: unknown } | null
      const status = result.status as { type?: unknown } | null
      if (!info || info.directory !== input.directory || info.workspaceID !== undefined || info.parentID != null) return
      if (
        !status ||
        Array.isArray(status) ||
        (status.type !== "busy" && status.type !== "retry" && status.type !== "idle")
      )
        return
      if (!reporter.rootEligible(id, info) || !reporter.registerMetadata(id, info)) return
      if (result.execution) reporter.execution(id, result.execution, observed, valid)
      else reporter.event({ type: "session.status", properties: { sessionID: id, status } }, observed, valid)
    } catch {
      // A failed or inconsistent native read must never clear pending decisions.
    } finally {
      sampling = false
      if (!disposed && current() && generations.get(id) !== stamp) retrySnapshot(id)
      void drainSnapshots()
    }
  }
  const unregister =
    typeof input.directory === "string" && isAbsolute(input.directory)
      ? registerAttachmentReporter(input.directory, {
          instance: reporter.instance,
          async observeStatus(id, signal, current) {
            if (!snapshotStatus || disposed || sampling || draining || queue.length || signal.aborted || !current())
              return
            if (now() - sampledAt < 1000) return
            sampledAt = now()
            await sample(id, signal, current)
          },
          async qualify(id, signal) {
            if (disposed || qualifying || signal.aborted) return false
            qualifying = true
            try {
              const result = await input.client.session.get({ path: { id }, throwOnError: true, signal })
              if (disposed || signal.aborted || result.data?.id !== id || result.data.directory !== input.directory)
                return false
              if ("workspaceID" in result.data && result.data.workspaceID !== undefined) return false
              if (result.data.parentID != null) {
                reporter.registerMetadata(id, result.data)
                return false
              }
              return reporter.rootEligible(id, result.data)
            } catch {
              return false
            } finally {
              qualifying = false
            }
          },
        })
      : async () => {}

  async function drain() {
    if (draining) return
    draining = true
    try {
      while (!disposed && queue.length) {
        const item = queue[0]!
        if (now() - item.time >= 1900) {
          queue.shift()
          reporter.event(item.event, item.time)
          continue
        }
        const id = reporter.metadataNeeded(item.event)
        if (id) {
          const controller = new AbortController()
          lookup = { id, controller }
          const timer = setTimeout(() => controller.abort(), 1900 - (now() - item.time))
          try {
            const cancelled = new Promise<undefined>((resolve) => {
              controller.signal.addEventListener("abort", () => resolve(undefined), { once: true })
            })
            const result = await Promise.race([
              input.client.session.get({ path: { id }, throwOnError: true, signal: controller.signal }),
              cancelled,
            ])
            if (!disposed && !controller.signal.aborted && now() - item.time < 1900)
              reporter.registerMetadata(id, result?.data)
          } catch {
            // Missing, malformed and unavailable metadata never establish eligibility.
          } finally {
            clearTimeout(timer)
            lookup = undefined
          }
          if (disposed) break
          // Do not retry a failed lookup for observations that arrived during it.
          if (reporter.metadataNeeded(item.event)) {
            for (let i = queue.length - 1; i >= 0; i--) {
              if (reporter.metadataNeeded(queue[i]!.event) === id) queue.splice(i, 1)
            }
            continue
          }
        }
        // Deletion may have removed this item while its lookup was pending.
        if (queue[0] !== item) continue
        queue.shift()
        reporter.event(item.event, item.time)
      }
    } finally {
      draining = false
      void drainSnapshots()
    }
  }

  return {
    event(event: unknown) {
      if (disposed || !nativeEventType(event)) return
      const native = event as { type: string; properties?: { sessionID?: string; info?: { id?: string } } }
      const id = native.properties?.sessionID ?? native.properties?.info?.id
      if (id) invalidate(id)
      const deletion = event as { type?: string; properties?: { info?: { id?: string } } }
      if (deletion?.type === "session.deleted") {
        const id = deletion.properties?.info?.id
        if (id) {
          generations.delete(id)
          refresh.delete(id)
        }
        for (let i = queue.length - 1; i >= 0; i--) {
          const queued = queue[i]!.event as { properties?: { sessionID?: string; info?: { id?: string } } }
          if (id && (queued?.properties?.sessionID === id || queued?.properties?.info?.id === id)) queue.splice(i, 1)
        }
        if (id && lookup?.id === id) lookup.controller.abort()
        // Overflow cannot emit out of order or discard an earlier deletion fence.
        if (queue.length >= 32) {
          reporter.event(event, now() - 1900)
          return
        }
      }
      if (queue.length >= 32) return
      queue.push({ event, time: now() })
      if (id && native.type !== "session.deleted") requestSnapshot(id)
      void drain()
    },
    async dispose() {
      disposed = true
      unsubscribe?.()
      controller.abort()
      refresh.clear()
      generations.clear()
      queue.length = 0
      lookup?.controller.abort()
      await unregister()
      await reporter.dispose()
    },
  }
}
