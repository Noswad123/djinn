import { LayerNode } from "@opencode-ai/core/effect/layer-node"
import { Effect, Layer, Option, Schema, Context } from "effect"
import { NonNegativeInt } from "@opencode-ai/core/schema"
import {
  canonicalProvider,
  importedProviders,
  LEGACY_IMPORTED,
  parseAuth,
  providerKey,
  REFRESH_INFLIGHT,
  withAuthLock,
} from "./store"

export const OAUTH_DUMMY_KEY = "opencode-oauth-dummy-key"

const fail = () =>
  new AuthError({ message: "Could not access auth data; check the Djinn auth store and any explicit auth override" })

export class Oauth extends Schema.Class<Oauth>("OAuth")({
  type: Schema.Literal("oauth"),
  refresh: Schema.String,
  access: Schema.String,
  expires: NonNegativeInt,
  accountId: Schema.optional(Schema.String),
  enterpriseUrl: Schema.optional(Schema.String),
}) {}

export class Api extends Schema.Class<Api>("ApiAuth")({
  type: Schema.Literal("api"),
  key: Schema.String,
  metadata: Schema.optional(Schema.Record(Schema.String, Schema.String)),
}) {}

export class WellKnown extends Schema.Class<WellKnown>("WellKnownAuth")({
  type: Schema.Literal("wellknown"),
  key: Schema.String,
  token: Schema.String,
}) {}

export const Info = Schema.Union([Oauth, Api, WellKnown]).annotate({ discriminator: "type", identifier: "Auth" })
export type Info = Schema.Schema.Type<typeof Info>

export class AuthError extends Schema.TaggedErrorClass<AuthError>()("AuthError", {
  message: Schema.String,
  cause: Schema.optional(Schema.Defect()),
}) {}

export interface Interface {
  readonly get: (providerID: string) => Effect.Effect<Info | undefined, AuthError>
  readonly all: () => Effect.Effect<Record<string, Info>, AuthError>
  readonly set: (key: string, info: Info) => Effect.Effect<void, AuthError>
  readonly remove: (key: string) => Effect.Effect<void, AuthError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Auth") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const decode = Schema.decodeUnknownOption(Info)

    const read = Effect.tryPromise({
      try: async () =>
        process.env.OPENCODE_AUTH_CONTENT !== undefined
          ? parseAuth(process.env.OPENCODE_AUTH_CONTENT)
          : withAuthLock((store) => store.read()),
      catch: fail,
    })

    const all = Effect.fn("Auth.all")(function* () {
      const data = yield* read
      return Object.fromEntries(
        [...new Set(Object.keys(data).map(canonicalProvider))].flatMap((id) => {
          const info = decode(data[providerKey(data, id)!])
          return Option.isSome(info) ? [[id, info.value] as const] : []
        }),
      )
    })

    const get = Effect.fn("Auth.get")(function* (providerID: string) {
      const data = yield* read
      const key = providerKey(data, providerID)
      if (key === undefined) return undefined
      const info = decode(data[key])
      if (Option.isNone(info))
        return yield* new AuthError({ message: "Invalid credential in auth data for requested provider" })
      return info.value
    })

    const set = Effect.fn("Auth.set")(function* (key: string, info: Info) {
      yield* mutate(key, info)
    })

    const remove = Effect.fn("Auth.remove")(function* (key: string) {
      yield* mutate(key)
    })

    const mutate = (key: string, info?: Info) =>
      Effect.tryPromise({
        try: async () => {
          const norm = canonicalProvider(key)
          if (norm.startsWith("_djinn_")) throw new Error("Reserved auth provider ID")
          await withAuthLock(async (store) => {
            const data = await store.read()
            for (const entry of Object.keys(data)) {
              if (canonicalProvider(entry) === norm) delete data[entry]
            }
            if (info)
              Object.defineProperty(data, norm, { value: info, enumerable: true, configurable: true, writable: true })
            data[LEGACY_IMPORTED] = [...new Set([...importedProviders(data), norm])]
            await store.write(data)
            if (norm === "openai" && REFRESH_INFLIGHT in data) {
              delete data[REFRESH_INFLIGHT]
              await store.write(data)
            }
            if (info && norm === "openai" && process.env.OPENAI_API_KEY)
              console.warn("OPENAI_API_KEY may mask the saved OpenAI credential")
            if (process.env.OPENCODE_AUTH_CONTENT !== undefined)
              console.warn("OPENCODE_AUTH_CONTENT masks changes saved to the Djinn auth store")
          })
        },
        catch: fail,
      })

    return Service.of({ get, all, set, remove })
  }),
)

export const node = LayerNode.make({ service: Service, layer: layer, deps: [] })

export * as Auth from "."
