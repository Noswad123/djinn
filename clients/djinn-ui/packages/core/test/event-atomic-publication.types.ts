import { Cause, Context, Effect } from "effect"
import type { SqlError } from "effect/unstable/sql/SqlError"
import { EventV2 } from "../src/event"

type Equal<A, B> = (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false
type Assert<T extends true> = T

class Required extends Context.Service<Required, { readonly answer: 42 }>()("test/AtomicPublication/Required") {}
type BodyFailure = { readonly _tag: "BodyFailure"; readonly detail: "retained" }
type BodySuccess = { kind: "ok"; value: 42 }

// Never executed or imported by runtime tests. The package compiler must infer all
// three body parameters through the actual method call, not a manually instantiated return type.
function example(events: EventV2.Interface) {
  const body = Effect.gen(function* () {
    const required = yield* Required
    if (required.answer === 42) return { kind: "ok" as const, value: required.answer }
    return yield* Effect.fail<BodyFailure>({ _tag: "BodyFailure", detail: "retained" })
  })
  return events.withAtomicPublish("ses_compile_fixture", body)
}

type Result = ReturnType<typeof example>
export type SuccessIsPreserved = Assert<Equal<Effect.Success<Result>, BodySuccess>>
export type RequiredServiceIsPreserved = Assert<Equal<Effect.Services<Result>, Required>>
export type TypedErrorIsPreserved = Assert<Equal<Effect.Error<Result>, EventV2.AtomicPublishError<BodyFailure>>>
export type CauseIsTyped = Assert<
  Equal<NonNullable<Effect.Error<Result>["cause"]>, Cause.Cause<BodyFailure | SqlError>>
>
export type TypedErrorIsNotErased = Assert<
  Equal<Effect.Error<Result> extends EventV2.AtomicPublishError<never> ? true : false, false>
>
export type EnvironmentIsNotErased = Assert<Equal<Effect.Services<Result> extends never ? true : false, false>>
