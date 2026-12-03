import { createHash } from "node:crypto"
import { Buffer } from "node:buffer"
import { isProxy, isUint8Array } from "node:util/types"
import { ClosedJson } from "../closed-json"

export type JsonValue = null | boolean | number | string | JsonValue[] | { [key: string]: JsonValue }
export const OBJECT_LIMIT = 1048576
export const FRAME_LIMIT = 524288

// Capture the platform intrinsics, not any property on a caller-supplied view.
const typedArrayPrototype = Object.getPrototypeOf(Uint8Array.prototype)
const viewByteLength = Object.getOwnPropertyDescriptor(typedArrayPrototype, "byteLength")!.get!
const viewByteOffset = Object.getOwnPropertyDescriptor(typedArrayPrototype, "byteOffset")!.get!
const viewBuffer = Object.getOwnPropertyDescriptor(typedArrayPrototype, "buffer")!.get!
const arrayPrototype = Array.prototype
const uint8Prototype = Uint8Array.prototype
const bufferPrototype = Buffer.prototype

function bytesView(raw: Uint8Array, limit = Number.POSITIVE_INFINITY): Uint8Array {
  // instanceof can traverse a Proxy prototype even when raw itself is not a Proxy.
  requireValue(!isProxy(raw) && isUint8Array(raw), "bytes")
  const size: number = Reflect.apply(viewByteLength, raw, [])
  requireValue(size <= limit, "size_limit")
  const prototype = Object.getPrototypeOf(raw)
  requireValue(prototype === uint8Prototype || prototype === bufferPrototype, "data_only_bytes")
  for (const name of ["byteLength", "byteOffset", "buffer", "length", "constructor"])
    requireValue(!Object.hasOwn(raw, name), "data_only_bytes")
  requireValue(Object.getOwnPropertySymbols(raw).length === 0, "data_only_bytes")
  try {
    // Fixed-length ordinary view: no caller buffer/offset/constructor/iterator/species
    // lookup or caller-controlled prototype can reach TextDecoder or crypto.update.
    return new Uint8Array(Reflect.apply(viewBuffer, raw, []), Reflect.apply(viewByteOffset, raw, []), size)
  } catch {
    throw new CodecError("bytes")
  }
}

/** A codec failure, not a delivery outcome or evidence about an external receiver. */
export class CodecError extends Error {
  readonly code = "invalid_codec_data"
  constructor(readonly reason: string) {
    super(`Native delivery codec: ${reason}`)
  }
}

export function requireValue(condition: unknown, reason: string): asserts condition {
  if (!condition) throw new CodecError(reason)
}

export function scalar(value: string) {
  requireValue(typeof value === "string", "text")
  requireValue(!/[\ud800-\udfff]/u.test(value), "unicode_scalar")
}

export function utf8(text: string): Uint8Array {
  scalar(text)
  return new TextEncoder().encode(text)
}

export function byteLength(text: string) {
  return utf8(text).byteLength
}

export function rawHash(bytes: Uint8Array): string {
  return createHash("sha256").update(bytesView(bytes)).digest("hex")
}

export function utf8Hash(text: string): string {
  return rawHash(utf8(text))
}

export function rawText(raw: string | Uint8Array, limit = OBJECT_LIMIT): string {
  if (typeof raw === "string") {
    requireValue(raw.length <= limit && byteLength(raw) <= limit, "size_limit")
    requireValue(!raw.startsWith("\ufeff"), "bom")
    return raw
  }
  const view = bytesView(raw, limit)
  let text: string
  try {
    // Retain BOM so it can be rejected, rather than silently stripped by TextDecoder.
    text = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(view)
  } catch {
    throw new CodecError("utf8")
  }
  requireValue(!text.startsWith("\ufeff"), "bom")
  return text
}

/** Strict token profile + existing pure decoded-key duplicate/syntax parser. */
export function parseJson(raw: string | Uint8Array): JsonValue {
  const text = rawText(raw)
  let depth = 0
  for (const match of text.matchAll(/"(?:[^"\\]|\\.)*"|[{}\[\]:,]|[^\s{}\[\]:,]+/g)) {
    const token = match[0]
    if (token === "{" || token === "[") requireValue(++depth <= 16, "depth_limit")
    else if (token === "}" || token === "]") depth--
    else if (!token.startsWith('"') && ![":", ",", "true", "false", "null"].includes(token))
      requireValue(/^(0|[1-9][0-9]*)$/.test(token) && Number.isSafeInteger(Number(token)), "number_profile")
  }
  let value: unknown
  try {
    value = ClosedJson.parse(text)
  } catch (error) {
    throw new CodecError(
      error instanceof Error && error.message === "duplicate JSON key" ? "duplicate_key" : "json_syntax",
    )
  }
  // Also rejects escaped lone surrogates, non-ASCII keys and excessive encoded size.
  canonical(value)
  return value as JsonValue
}

/** Never invokes getters, toJSON or arbitrary prototype behavior. No normalization. */
export function canonical(value: unknown): string {
  const active = new Set<object>()
  let nodes = 0
  let bytes = 0
  function charge(text: string) {
    bytes += byteLength(text)
    requireValue(bytes <= OBJECT_LIMIT, "size_limit")
    return text
  }
  function visit(value: unknown, depth: number): string {
    requireValue(++nodes <= OBJECT_LIMIT, "size_limit")
    if (value === null) return charge("null")
    if (typeof value === "boolean") return charge(value ? "true" : "false")
    if (typeof value === "number") {
      requireValue(Number.isSafeInteger(value) && value >= 0 && !Object.is(value, -0), "number_profile")
      return charge(String(value))
    }
    if (typeof value === "string") {
      requireValue(value.length <= OBJECT_LIMIT, "size_limit")
      scalar(value)
      return charge(JSON.stringify(value))
    }
    requireValue(typeof value === "object" && value !== null, "json_value")
    requireValue(!isProxy(value), "data_only")
    requireValue(depth < 16 && !active.has(value), "depth_or_cycle")
    const array = Array.isArray(value)
    const prototype = Object.getPrototypeOf(value)
    requireValue(
      array ? prototype === arrayPrototype : prototype === Object.prototype || prototype === null,
      "data_only",
    )
    active.add(value)
    const descriptors = Object.getOwnPropertyDescriptors(value)
    requireValue(Object.getOwnPropertySymbols(value).length === 0, "data_only")
    const names = Object.keys(descriptors).filter((name) => !array || name !== "length")
    for (const name of names) {
      requireValue(descriptors[name].enumerable && Object.hasOwn(descriptors[name], "value"), "data_only")
      requireValue(/^[\x20-\x7e]*$/.test(name), "ascii_keys")
    }
    let result: string
    if (array) {
      requireValue(names.length === value.length && names.every((name, i) => name === String(i)), "dense_array")
      const entries = names.map((name) => visit(descriptors[name].value, depth + 1))
      for (let i = 1; i < entries.length; i++) charge(",")
      result = charge("[") + entries.join(",") + charge("]")
    } else {
      const entries = names
        .sort()
        .map((name) => charge(JSON.stringify(name)) + charge(":") + visit(descriptors[name].value, depth + 1))
      for (let i = 1; i < entries.length; i++) charge(",")
      result = charge("{") + entries.join(",") + charge("}")
    }
    active.delete(value)
    return result
  }
  return visit(value, 0)
}

export function canonicalBytes(value: unknown): Uint8Array {
  return utf8(canonical(value))
}
