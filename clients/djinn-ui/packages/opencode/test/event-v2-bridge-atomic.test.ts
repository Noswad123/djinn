import { expect, test } from "bun:test"
import { Effect, Layer } from "effect"
import { AppNodeBuilder } from "@opencode-ai/core/effect/app-node-builder"
import { EventV2 } from "@opencode-ai/core/event"
import { AbsolutePath } from "@opencode-ai/core/schema"
import { Location } from "@opencode-ai/core/location"
import { Project } from "@opencode-ai/core/project"
import { WorkspaceV2 } from "@opencode-ai/core/workspace"
import { Message, Part, sessionID, run, message, part, receipt } from "../../core/test/event-atomic-fixture"
import { EventV2Bridge } from "../src/event-v2-bridge"
import { GlobalBus } from "../src/bus/global"
import { WorkspaceRef } from "../src/effect/instance-ref"

// Real application integration stays in the package owning the @/* alias graph.
// The imported core fixture contains helpers only, not registrations from another .test.ts.
test("bridge forwards the boundary and emits original routed events only after COMMIT", () =>
  run(({ db, events }) =>
    Effect.gen(function* () {
      const layer = AppNodeBuilder.build(EventV2Bridge.node, [[EventV2.node, Layer.succeed(EventV2.Service, events)]])
      yield* Effect.gen(function* () {
        const bridge = yield* EventV2Bridge.Service
        const seen: string[] = []
        const workspaces: (string | undefined)[] = []
        const observe = (event: Parameters<typeof GlobalBus.emit>[1]) => {
          expect(event.directory).toBe("/fixture/atomic")
          expect(event.project).toBe("prj_atomic")
          workspaces.push(event.workspace)
          seen.push(event.payload.type)
        }
        yield* Effect.acquireRelease(
          Effect.sync(() => GlobalBus.on("event", observe)),
          () => Effect.sync(() => GlobalBus.off("event", observe)),
        )
        yield* bridge.withAtomicPublish(
          sessionID,
          Effect.gen(function* () {
            yield* bridge.publish(Message, message(), {
              location: new Location.Info({
                directory: AbsolutePath.make("/fixture/atomic"),
                workspaceID: WorkspaceV2.ID.make("wrk_first"),
                project: { id: Project.ID.make("prj_atomic"), directory: AbsolutePath.make("/fixture") },
              }),
            })
            yield* bridge.publish(Part, part(), {
              location: new Location.Info({
                directory: AbsolutePath.make("/fixture/atomic"),
                workspaceID: WorkspaceV2.ID.make("wrk_second"),
                project: { id: Project.ID.make("prj_atomic"), directory: AbsolutePath.make("/fixture") },
              }),
              commit: () => receipt(db),
            })
            expect(seen).toEqual([])
          }),
        )
        expect(seen).toEqual([Message.type, "sync", Part.type, "sync"])
        expect(workspaces).toEqual(["wrk_first", "wrk_first", "wrk_second", "wrk_second"])
      }).pipe(
        Effect.provideService(WorkspaceRef, WorkspaceV2.ID.make("wrk_wrong_flush_context")),
        Effect.provide(layer),
      )
    }),
  ))
