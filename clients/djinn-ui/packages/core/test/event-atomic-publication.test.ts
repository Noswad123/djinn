import { describe, expect, test } from "bun:test"
import { Cause, Deferred, Effect, Exit, Fiber, Option, Schema, Stream } from "effect"
import { EventV2 } from "../src/event"
import { Session } from "@opencode-ai/schema/session"
import { Message, Part, sessionID, run, message, part, receipt, pair, rows } from "./event-atomic-fixture"
import type { Fixture } from "./event-atomic-fixture"

function failure<A, E>(exit: Exit.Exit<A, EventV2.AtomicPublishError<E>>) {
  expect(Exit.isFailure(exit)).toBe(true)
  if (!Exit.isFailure(exit)) throw new Error("Expected atomic failure")
  const reason = Cause.findErrorOption(exit.cause)
  expect(Option.isSome(reason)).toBe(true)
  if (Option.isNone(reason)) throw new Error(Cause.pretty(exit.cause))
  expect(reason.value).toBeInstanceOf(EventV2.AtomicPublishError)
  return reason.value
}

const empty = (db: Fixture["db"]) =>
  rows(db).pipe(
    Effect.tap((value) => {
      return Effect.sync(() => expect(Object.values(value).map((list) => list.length)).toEqual([0, 0, 0, 0, 0]))
    }),
  )

describe("EventV2 bounded atomic publication (real fixture SQLite)", () => {
  test("complete message, part, sequence and receipt commit together; every notification waits", () =>
    run(({ db, events }) =>
      Effect.gen(function* () {
        const seen: string[] = []
        const typed = yield* events.subscribe(Message).pipe(
          Stream.take(1),
          Stream.runForEach(() =>
            Effect.sync(() => {
              seen.push("typed")
            }),
          ),
          Effect.forkScoped,
        )
        const all = yield* events.all().pipe(
          Stream.take(2),
          Stream.runForEach(() =>
            Effect.sync(() => {
              seen.push("all")
            }),
          ),
          Effect.forkScoped,
        )
        let durableReads = 0
        // The durable stream's initial empty read completes before publication begins.
        const durable = yield* events.durable({ aggregateID: sessionID }).pipe(
          Stream.take(2),
          Stream.runForEach(() =>
            Effect.sync(() => {
              durableReads++
              seen.push("durable")
            }),
          ),
          Effect.forkScoped,
        )
        yield* Effect.yieldNow
        yield* events.listen((event) =>
          Effect.gen(function* () {
            expect(Option.isNone(yield* Effect.serviceOption(db.$client.transactionService))).toBe(true)
            expect((yield* rows(db)).receipts).toHaveLength(1)
            seen.push(event.type)
          }).pipe(Effect.orDie),
        )
        const result = yield* events.withAtomicPublish(
          sessionID,
          Effect.gen(function* () {
            const result = yield* pair({ db, events })
            yield* Effect.yieldNow
            expect(seen).toEqual([])
            expect(durableReads).toBe(0)
            return result
          }),
        )
        yield* Fiber.join(typed)
        yield* Fiber.join(all)
        yield* Fiber.join(durable)
        expect(result.map((event) => event.durable?.seq)).toEqual([0, 1])
        expect(seen.filter((name) => name.startsWith("message."))).toEqual([Message.type, Part.type])
        expect(Object.values(yield* rows(db)).map((list) => list.length)).toEqual([1, 1, 1, 2, 1])
      }),
    ))

  test("rollback emits no durable wake, typed/all or listener notice (including attempted reads)", async () => {
    const ready = Deferred.makeUnsafe<void>()
    let reads = 0
    await run(
      ({ db, events }) =>
        Effect.gen(function* () {
          const seen: string[] = []
          yield* events.durable({ aggregateID: sessionID }).pipe(
            Stream.runForEach(() =>
              Effect.sync(() => {
                seen.push("durable")
              }),
            ),
            Effect.forkScoped,
          )
          yield* events.subscribe(Message).pipe(
            Stream.runForEach(() =>
              Effect.sync(() => {
                seen.push("typed")
              }),
            ),
            Effect.forkScoped,
          )
          yield* events.all().pipe(
            Stream.runForEach(() =>
              Effect.sync(() => {
                seen.push("all")
              }),
            ),
            Effect.forkScoped,
          )
          yield* events.listen(() =>
            Effect.sync(() => {
              seen.push("listener")
            }),
          )
          yield* Deferred.await(ready)
          yield* Effect.yieldNow
          expect(reads).toBe(1)
          const exit = yield* events
            .withAtomicPublish(
              sessionID,
              pair({ db, events }).pipe(
                Effect.andThen(Effect.yieldNow),
                Effect.tap(() =>
                  Effect.sync(() => {
                    expect(reads).toBe(1)
                    expect(seen).toEqual([])
                  }),
                ),
                Effect.andThen(Effect.die("rollback after complete pair")),
              ),
            )
            .pipe(Effect.exit)
          expect(failure(exit).outcome).toBe("unknown")
          yield* Effect.yieldNow
          expect(reads).toBe(1)
          expect(seen).toEqual([])
          yield* empty(db)
        }),
      {
        beforeAggregateRead: () =>
          Effect.sync(() => {
            reads++
          }).pipe(Effect.andThen(Deferred.succeed(ready, undefined)), Effect.asVoid),
      },
    )
  })

  for (const fault of ["statement", "projector", "hook", "encoding", "body"] as const) {
    test(`${fault} failure rolls back projections/events/seq/receipt and emits nothing`, () =>
      run(({ db, events }) =>
        Effect.gen(function* () {
          const seen: string[] = []
          yield* events.listen((event) =>
            Effect.sync(() => {
              seen.push(event.type)
            }),
          )
          if (fault === "projector") yield* events.project(Part, () => Effect.die("projector fault"))
          const exit = yield* events
            .withAtomicPublish(
              sessionID,
              Effect.gen(function* () {
                yield* events.publish(Message, message())
                if (fault === "encoding") {
                  // Intentionally invalid runtime data; encoding must fail inside the protected publisher.
                  yield* events.publish(Part, { ...part(), time: "invalid" } as unknown as (typeof Part.Type)["data"])
                  return
                }
                yield* events.publish(Part, part(), {
                  commit: () =>
                    receipt(db).pipe(
                      Effect.andThen(
                        fault === "hook"
                          ? Effect.die("hook fault")
                          : fault === "statement"
                            ? db.run("INSERT INTO no_such_fixture_table VALUES (1)").pipe(Effect.orDie, Effect.asVoid)
                            : Effect.void,
                      ),
                    ),
                })
                if (fault === "body") return yield* Effect.fail("typed body error" as const)
              }),
            )
            .pipe(Effect.exit)
          expect(failure(exit).outcome).toBe("unknown")
          if (fault === "body") expect(String(failure(exit).cause)).toContain("typed body error")
          yield* empty(db)
          expect(seen).toEqual([])
        }),
      ))
  }

  for (const fault of [
    "caught_encoding",
    "caught_defect",
    "caught_hook_interrupt",
    "enclosing_savepoint",
    "projector_reentry",
  ] as const) {
    test(`${fault} poisons even when caught`, () =>
      run(({ db, events }) =>
        Effect.gen(function* () {
          const seen: string[] = []
          yield* events.listen((event) =>
            Effect.sync(() => {
              seen.push(event.type)
            }),
          )
          if (fault === "projector_reentry")
            yield* events.project(Part, () =>
              events.publish(Message, message("msg_reentry")).pipe(Effect.exit, Effect.asVoid),
            )
          const exit = yield* events
            .withAtomicPublish(
              sessionID,
              Effect.gen(function* () {
                yield* events.publish(Message, message())
                if (fault === "enclosing_savepoint") {
                  yield* db
                    .transaction(() =>
                      events.publish(Part, part()).pipe(Effect.andThen(Effect.die("rollback enclosing scope"))),
                    )
                    .pipe(Effect.exit)
                } else if (fault === "caught_encoding") {
                  yield* events
                    .publish(Part, { ...part(), time: "invalid" } as unknown as (typeof Part.Type)["data"])
                    .pipe(Effect.exit)
                } else {
                  yield* events
                    .publish(Part, part(), {
                      commit: () =>
                        fault === "caught_defect"
                          ? Effect.die("caught publication defect")
                          : fault === "caught_hook_interrupt"
                            ? Effect.interrupt
                            : receipt(db),
                    })
                    .pipe(Effect.exit)
                }
              }),
            )
            .pipe(Effect.exit)
          expect(failure(exit).outcome).toBe("unknown")
          yield* empty(db)
          expect(seen).toEqual([])
        }),
      ))
  }

  test("ambient transaction rejects before body and preserves its caller's SQL", () =>
    run(({ db, events }) =>
      Effect.gen(function* () {
        let called = false
        yield* db.transaction(() =>
          Effect.gen(function* () {
            yield* db.run("INSERT INTO atomic_message VALUES ('outer', 'fixture', '{}')")
            const exit = yield* events
              .withAtomicPublish(
                sessionID,
                Effect.sync(() => {
                  called = true
                }),
              )
              .pipe(Effect.exit)
            expect(failure(exit).reason).toBe("ambient_transaction")
            expect(failure(exit).outcome).toBe("rejected")
          }),
        )
        expect(called).toBe(false)
        expect((yield* rows(db)).messages).toHaveLength(1)
      }),
    ))

  for (const operation of [
    "nondurable",
    "wrong_aggregate",
    "fourth",
    "nested",
    "replay",
    "replayAll",
    "remove",
    "claim",
  ] as const) {
    test(`${operation} rejects and poisons active boundary`, () =>
      run(({ db, events }) =>
        Effect.gen(function* () {
          const exit = yield* events
            .withAtomicPublish(
              sessionID,
              Effect.gen(function* () {
                yield* events.publish(Message, message())
                const invalid =
                  operation === "nondurable"
                    ? events.publish(EventV2.define({ type: "test.atomic.live", schema: { text: Schema.String } }), {
                        text: "no",
                      })
                    : operation === "wrong_aggregate"
                      ? events.publish(Message, message("msg_other", Session.ID.make("ses_other")))
                      : operation === "nested"
                        ? events.withAtomicPublish(sessionID, Effect.void)
                        : operation === "replay"
                          ? events.replay({
                              id: EventV2.ID.create(),
                              type: "invalid",
                              seq: 0,
                              aggregateID: sessionID,
                              data: {},
                            })
                          : operation === "replayAll"
                            ? events.replayAll([])
                            : operation === "remove"
                              ? events.remove(sessionID)
                              : operation === "claim"
                                ? events.claim(sessionID, "owner")
                                : Effect.gen(function* () {
                                    for (const suffix of ["_2", "_3", "_4"])
                                      yield* events.publish(Message, message(`msg_atomic${suffix}`))
                                  })
                yield* invalid.pipe(Effect.exit)
              }),
            )
            .pipe(Effect.exit)
          expect(failure(exit).outcome).toBe("unknown")
          yield* empty(db)
        }),
      ))
  }

  test("three publications succeed; zero-event reconciliation preserves typed result", () =>
    run(({ db, events }) =>
      Effect.gen(function* () {
        const value = yield* events.withAtomicPublish(sessionID, Effect.succeed({ retained: true as const }))
        expect(value).toEqual({ retained: true })
        yield* events.withAtomicPublish(
          sessionID,
          Effect.gen(function* () {
            for (const suffix of ["", "_2", "_3"]) yield* events.publish(Message, message(`msg_atomic${suffix}`))
          }),
        )
        expect((yield* rows(db)).events).toHaveLength(3)
      }),
    ))

  test("postcommit listener can publish and start a new boundary without reusing old contexts", () =>
    run(({ db, events }) =>
      Effect.gen(function* () {
        const seen: string[] = []
        yield* events.listen((event) =>
          Effect.gen(function* () {
            seen.push(event.type)
            expect(Option.isNone(yield* Effect.serviceOption(db.$client.transactionService))).toBe(true)
            if (event.type !== Part.type) return
            yield* events.withAtomicPublish(
              "ses_reentrant",
              events.publish(Message, message("msg_reentrant", Session.ID.make("ses_reentrant"))),
            )
          }).pipe(Effect.orDie),
        )
        yield* events.withAtomicPublish(sessionID, pair({ db, events }))
        expect(seen).toEqual([Message.type, Part.type, Message.type])
        expect((yield* rows(db)).events).toHaveLength(3)
      }),
    ))

  test("concurrent success/poisoned buffers are isolated on the same database", () =>
    run(({ db, events }) =>
      Effect.gen(function* () {
        const seen: string[] = []
        yield* events.listen((event) =>
          Effect.sync(() => {
            seen.push(event.durable!.aggregateID)
          }),
        )
        const results = yield* Effect.all(
          [
            events.withAtomicPublish(sessionID, pair({ db, events })).pipe(Effect.exit),
            events
              .withAtomicPublish(
                "ses_failed",
                pair({ db, events }, Session.ID.make("ses_failed"), "_bad").pipe(
                  Effect.andThen(Effect.die("abort second")),
                ),
              )
              .pipe(Effect.exit),
          ],
          { concurrency: "unbounded" },
        )
        expect(Exit.isSuccess(results[0])).toBe(true)
        expect(failure(results[1]).outcome).toBe("unknown")
        expect(seen).toEqual([sessionID, sessionID])
        expect((yield* rows(db)).events).toHaveLength(2)
      }),
    ))

  test("real deferred-constraint COMMIT failure remains unknown and rolls back", () =>
    run(({ db, events }) =>
      Effect.gen(function* () {
        yield* db.run("CREATE TABLE commit_parent (id INTEGER PRIMARY KEY)")
        yield* db.run(
          "CREATE TABLE commit_child (id INTEGER REFERENCES commit_parent(id) DEFERRABLE INITIALLY DEFERRED)",
        )
        const seen: string[] = []
        yield* events.listen((event) =>
          Effect.sync(() => {
            seen.push(event.type)
          }),
        )
        const exit = yield* events
          .withAtomicPublish(
            sessionID,
            pair({ db, events }).pipe(Effect.andThen(db.run("INSERT INTO commit_child VALUES (99)"))),
          )
          .pipe(Effect.exit)
        expect(failure(exit).outcome).toBe("unknown")
        yield* empty(db)
        expect(seen).toEqual([])
      }),
    ))

  test("COMMIT executed but result lost is unknown, not rollback or a flush", () =>
    run(
      ({ db, events }) =>
        Effect.gen(function* () {
          const seen: string[] = []
          yield* events.listen((event) =>
            Effect.sync(() => {
              seen.push(event.type)
            }),
          )
          const exit = yield* events.withAtomicPublish(sessionID, pair({ db, events })).pipe(Effect.exit)
          expect(failure(exit).outcome).toBe("unknown")
          expect((yield* rows(db)).receipts).toHaveLength(1)
          expect(seen).toEqual([])
        }),
      { afterCommit: Effect.die("injected lost commit result") },
    ))

  test("suppressed rollback failure cannot be reported as proven rejection", () =>
    run(
      ({ db, events }) =>
        Effect.gen(function* () {
          const exit = yield* events
            .withAtomicPublish(sessionID, pair({ db, events }).pipe(Effect.andThen(Effect.die("body fault"))))
            .pipe(Effect.exit)
          expect(failure(exit).outcome).toBe("unknown")
          // Connection may still have its uncommitted transaction; fixture teardown closes it.
        }),
      { beforeRollback: Effect.die("injected rollback failure") },
    ))

  test("interruption before commit rolls back and preserves interrupted cause", () =>
    run(({ db, events }) =>
      Effect.gen(function* () {
        const entered = yield* Deferred.make<void>()
        const fiber = yield* events
          .withAtomicPublish(
            sessionID,
            pair({ db, events }).pipe(
              Effect.andThen(Deferred.succeed(entered, undefined)),
              Effect.andThen(Effect.never),
            ),
          )
          .pipe(Effect.forkScoped)
        yield* Deferred.await(entered)
        fiber.interruptUnsafe()
        const exit = yield* Fiber.await(fiber)
        const error = failure(exit)
        expect(error.outcome).toBe("unknown")
        expect(error.cause && Cause.hasInterrupts(error.cause)).toBe(true)
        yield* empty(db)
      }),
    ))

  test("interruption during masked COMMIT cannot undo admission or become rejection", async () => {
    const entered = Deferred.makeUnsafe<void>()
    const release = Deferred.makeUnsafe<void>()
    await run(
      ({ db, events }) =>
        Effect.gen(function* () {
          const fiber = yield* events.withAtomicPublish(sessionID, pair({ db, events })).pipe(Effect.forkScoped)
          yield* Deferred.await(entered)
          fiber.interruptUnsafe()
          yield* Deferred.succeed(release, undefined)
          const error = failure(yield* Fiber.await(fiber))
          expect(error.outcome).toBe("committed")
          expect(error.reason).toBe("notification_failed")
          expect((yield* rows(db)).receipts).toHaveLength(1)
        }),
      {
        beforeCommit: Deferred.succeed(entered, undefined).pipe(Effect.andThen(Deferred.await(release)), Effect.asVoid),
      },
    )
  })

  test("listener interruption is bounded committed flush failure, not unlimited masking", () =>
    run(({ db, events }) =>
      Effect.gen(function* () {
        const entered = yield* Deferred.make<void>()
        yield* events.listen(() => Deferred.succeed(entered, undefined).pipe(Effect.andThen(Effect.never)))
        const fiber = yield* events.withAtomicPublish(sessionID, pair({ db, events })).pipe(Effect.forkScoped)
        yield* Deferred.await(entered)
        fiber.interruptUnsafe()
        const error = failure(yield* Fiber.await(fiber))
        expect(error.outcome).toBe("committed")
        expect(error.reason).toBe("notification_failed")
        expect((yield* rows(db)).receipts).toHaveLength(1)
      }),
    ))
})
