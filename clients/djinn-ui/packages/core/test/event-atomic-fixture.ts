import { mkdtemp, rm } from "node:fs/promises"
import path from "node:path"
import { Effect, Layer, Schema } from "effect"
import type { Scope } from "effect"
import type { Connection } from "effect/unstable/sql/SqlConnection"
import { EffectDrizzleSqlite } from "@opencode-ai/effect-drizzle-sqlite"
import { SessionV1 } from "@opencode-ai/schema/session-v1"
import { Session } from "@opencode-ai/schema/session"
import { sql } from "drizzle-orm"
import { Database } from "../src/database/database"
import { layer as sqliteLayer } from "../src/database/sqlite.bun"
import { EventV2 } from "../src/event"
import { EventSequenceTable, EventTable } from "../src/event/sql"

// Core-only fixture helpers: no application imports or test registration side effects.
export const Message = SessionV1.Event.MessageUpdated
export const Part = SessionV1.Event.PartUpdated
const decodeMessage = Schema.decodeUnknownSync(Message.data)
const decodePart = Schema.decodeUnknownSync(Part.data)
export const sessionID = Session.ID.make("ses_atomic_fixture")

export type Fixture = { db: Database.Interface["db"]; events: EventV2.Interface }
type Faults = {
  beforeCommit?: Effect.Effect<void>
  afterCommit?: Effect.Effect<void>
  beforeRollback?: Effect.Effect<void>
  beforeAggregateRead?: (aggregateID: string) => Effect.Effect<void>
}

// Explicit disk-backed isolated DB; no Database.layerFromPath, migrations, app runtime or user stores.
export async function run<A, E>(body: (fixture: Fixture) => Effect.Effect<A, E, Scope.Scope>, faults: Faults = {}) {
  const root = process.env.ARC0023_TEST_ROOT
  if (!root || !path.isAbsolute(root)) throw new Error("ARC0023_TEST_ROOT must select an owned disk-backed run")
  if (process.env.OPENCODE_DB === ":memory:")
    throw new Error("Disable the package memory-DB preload for this isolated run")
  const directory = await mkdtemp(path.join(root, "atomic-"))
  try {
    const database = Layer.effect(
      Database.Service,
      Effect.gen(function* () {
        const db = yield* EffectDrizzleSqlite.makeWithDefaults()
        yield* db.run("PRAGMA foreign_keys = ON")
        yield* db.run(
          "CREATE TABLE event_sequence (aggregate_id TEXT PRIMARY KEY, seq INTEGER NOT NULL, owner_id TEXT)",
        )
        yield* db.run(
          "CREATE TABLE event (id TEXT PRIMARY KEY, aggregate_id TEXT NOT NULL REFERENCES event_sequence(aggregate_id), seq INTEGER NOT NULL, type TEXT NOT NULL, data TEXT NOT NULL, UNIQUE(aggregate_id,seq))",
        )
        yield* db.run("CREATE TABLE atomic_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, data TEXT NOT NULL)")
        yield* db.run(
          "CREATE TABLE atomic_part (id TEXT PRIMARY KEY, message_id TEXT NOT NULL REFERENCES atomic_message(id), data TEXT NOT NULL)",
        )
        yield* db.run(
          "CREATE TABLE atomic_receipt (id TEXT PRIMARY KEY, message_id TEXT NOT NULL REFERENCES atomic_message(id))",
        )
        // Fault seams wrap the real reserved SQLite connection, not an unrelated transaction mock.
        if (faults.beforeCommit || faults.afterCommit || faults.beforeRollback) {
          const reserve = db.$client.reserve.pipe(
            Effect.map(
              (connection): Connection => ({
                ...connection,
                executeUnprepared(query, params, transform) {
                  const command = query.toLowerCase()
                  return (
                    command === "commit"
                      ? (faults.beforeCommit ?? Effect.void)
                      : command === "rollback"
                        ? (faults.beforeRollback ?? Effect.void)
                        : Effect.void
                  ).pipe(
                    Effect.andThen(() => connection.executeUnprepared(query, params, transform)),
                    Effect.tap(() => (command === "commit" ? (faults.afterCommit ?? Effect.void) : Effect.void)),
                  )
                },
              }),
            ),
          )
          Object.assign(db.$client, { reserve })
        }
        return { db }
      }),
    ).pipe(Layer.provide(sqliteLayer({ filename: path.join(directory, "fixture.sqlite") })))
    const layer = EventV2.layerWith({ beforeAggregateRead: faults.beforeAggregateRead }).pipe(
      Layer.provideMerge(database),
    )
    return await Effect.gen(function* () {
      const { db } = yield* Database.Service
      const events = yield* EventV2.Service
      yield* events.project(Message, (event) =>
        db
          .run(
            sql`
        INSERT INTO atomic_message VALUES (${event.data.info.id}, ${event.data.sessionID}, ${JSON.stringify(event.data.info)})
      `,
          )
          .pipe(Effect.orDie, Effect.asVoid),
      )
      yield* events.project(Part, (event) =>
        db
          .run(
            sql`
        INSERT INTO atomic_part VALUES (${event.data.part.id}, ${event.data.part.messageID}, ${JSON.stringify(event.data.part)})
      `,
          )
          .pipe(Effect.orDie, Effect.asVoid),
      )
      return yield* body({ db, events })
    }).pipe(Effect.provide(layer), Effect.scoped, Effect.runPromise)
  } finally {
    await rm(directory, { recursive: true, force: true })
  }
}

export function message(id = "msg_atomic", selected = sessionID) {
  return decodeMessage({
    sessionID: selected,
    info: {
      id,
      sessionID: selected,
      role: "user",
      agent: "fixture",
      time: { created: 1 },
      model: { providerID: "fixture", modelID: "fixture" },
    },
  })
}

export function part(id = "prt_atomic", messageID = "msg_atomic", selected = sessionID) {
  return decodePart({
    sessionID: selected,
    time: 1,
    part: {
      id,
      sessionID: selected,
      messageID,
      type: "text",
      text: "untrusted fixture data",
    },
  })
}

export const receipt = (db: Fixture["db"], id = "receipt", messageID = "msg_atomic") =>
  db.run(sql`INSERT INTO atomic_receipt VALUES (${id}, ${messageID})`).pipe(Effect.orDie, Effect.asVoid)

export const pair = (fixture: Fixture, selected = sessionID, suffix = "") =>
  Effect.gen(function* () {
    const first = yield* fixture.events.publish(Message, message(`msg_atomic${suffix}`, selected))
    const second = yield* fixture.events.publish(Part, part(`prt_atomic${suffix}`, `msg_atomic${suffix}`, selected), {
      commit: () => receipt(fixture.db, `receipt${suffix}`, `msg_atomic${suffix}`),
    })
    return [first, second]
  })

export const rows = (db: Fixture["db"]) =>
  Effect.gen(function* () {
    return {
      messages: yield* db.all("SELECT * FROM atomic_message"),
      parts: yield* db.all("SELECT * FROM atomic_part"),
      receipts: yield* db.all("SELECT * FROM atomic_receipt"),
      events: yield* db.select().from(EventTable).all(),
      sequences: yield* db.select().from(EventSequenceTable).all(),
    }
  })
