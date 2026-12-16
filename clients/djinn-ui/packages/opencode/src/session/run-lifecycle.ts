import { LayerNode } from "@opencode-ai/core/effect/layer-node"
import { Context, Effect, Layer } from "effect"
import type { SessionID } from "./schema"

export interface Event {
  readonly directory: string
  readonly workspaceID?: string
  readonly projectID: string
  readonly instanceID: string
  readonly sessionID: SessionID
  readonly runID: string
  // Ownership order within the instance, shared by owned and settled phases.
  readonly order: number
  readonly kind: "response" | "shell"
  readonly phase: "owned" | "settled"
  readonly outcome?: "completed" | "failed" | "cancelled" | "abandoned"
  readonly finish?: string
}

export interface Interface {
  readonly subscribe: (listener: (event: Event) => void) => () => void
  readonly current: (input: { directory: string; sessionID: string; workspaceID?: string }) => Event | undefined
  readonly observation: (input: {
    directory: string
    sessionID: string
    workspaceID?: string
  }) => { event: Event; age_ms: number; current: () => boolean } | undefined
  readonly publish: (event: Event) => void
}

export class Service extends Context.Service<Service, Interface>()("@opencode/RunLifecycle") {}

export function make(now = () => performance.now()): Interface {
  const listeners = new Set<(event: Event) => void>()
  const active = new Map<string, Event>()
  const settled = new Map<string, { event: Event; time: number }>()
  const prune = () => {
    for (const [id, entry] of settled) {
      if (now() - entry.time >= 30_000) settled.delete(id)
    }
  }
  const key = (input: { directory: string; sessionID: string; workspaceID?: string }) =>
    JSON.stringify([input.directory, input.workspaceID ?? null, input.sessionID])
  return Service.of({
    subscribe(listener) {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
    current(input) {
      const event = active.get(key(input))
      return event?.kind === "response" ? event : undefined
    },
    observation(input) {
      prune()
      const id = key(input)
      const event = active.get(id)
      if (event) return { event, age_ms: 0, current: () => active.get(id) === event }
      const entry = settled.get(id)
      if (!entry) return
      return {
        event: entry.event,
        age_ms: Math.floor(now() - entry.time),
        current: () => !active.has(id) && settled.get(id) === entry && now() - entry.time < 30_000,
      }
    },
    publish(event) {
      prune()
      const previous = active.get(key(event))
      if (event.phase === "owned") {
        const latest = previous ?? settled.get(key(event))?.event
        if (!latest || latest.instanceID !== event.instanceID || latest.order < event.order) {
          active.set(key(event), event)
          settled.delete(key(event))
        }
      } else if (previous?.runID === event.runID && previous.instanceID === event.instanceID) {
        active.delete(key(event))
        // Never evict another live settlement to admit more evidence.
        if (settled.size < 256) settled.set(key(event), { event, time: now() })
      }
      for (const listener of [...listeners]) {
        try {
          listener(event)
        } catch {}
      }
    },
  })
}

const layer = Layer.effect(
  Service,
  Effect.sync(() => make()),
)

export const node = LayerNode.make({ service: Service, layer, deps: [] })

export * as RunLifecycle from "./run-lifecycle"
