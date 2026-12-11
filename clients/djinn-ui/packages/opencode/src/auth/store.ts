import { constants } from "node:fs"
import fs from "node:fs/promises"
import os from "node:os"
import path from "node:path"
import { randomUUID } from "node:crypto"
import { Global } from "@opencode-ai/core/global"
import { Option, Schema } from "effect"
import { Info } from "."

export const REFRESH_INFLIGHT = "_djinn_openai_refresh_inflight_sha256"
export const LEGACY_IMPORTED = "_djinn_auth_legacy_imported"
export const FILE_LIMIT = 1024 * 1024
export type RawAuth = Record<string, unknown>
export interface LockedAuthStore {
  read(): Promise<RawAuth>
  write(data: RawAuth): Promise<void>
}

export function authPath() {
  return path.join(process.env.XDG_DATA_HOME || path.join(os.homedir(), ".local", "share"), "djinn", "auth.json")
}

let locking: ReturnType<typeof loadFlock> | undefined

async function loadFlock() {
  if (process.platform !== "darwin" && process.platform !== "linux") {
    throw new Error("Secure auth locking is unsupported on this platform")
  }
  try {
    const { dlopen, FFIType } = await import("bun:ffi")
    return dlopen(process.platform === "darwin" ? "/usr/lib/libSystem.B.dylib" : "libc.so.6", {
      flock: { args: [FFIType.i32, FFIType.i32], returns: FFIType.i32 },
    })
  } catch {
    throw new Error("Secure auth locking is unavailable on this platform")
  }
}

export function canonicalProvider(provider: string) {
  const norm = provider.replace(/\/+$/, "")
  return norm === "copilot" ? "github-copilot" : norm
}

// Prefer the canonical spelling, then match native's ordered alias lookup.
export function providerKey(data: RawAuth, provider: string) {
  const norm = canonicalProvider(provider)
  if (Object.hasOwn(data, norm)) return norm
  return Object.keys(data)
    .sort()
    .find((key) => canonicalProvider(key) === norm)
}

function object(value: unknown): value is RawAuth {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

export function parseAuth(content: string): RawAuth {
  if (Buffer.byteLength(content) > FILE_LIMIT) throw new Error("Auth data exceeds 1 MiB")
  try {
    const value: unknown = JSON.parse(content)
    if (object(value)) return value
  } catch {}
  throw new Error("Invalid auth store JSON")
}

async function readRaw(file: string): Promise<RawAuth> {
  const handle = await fs
    .open(file, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK)
    .catch((error) => {
      if (error.code === "ENOENT") return undefined
      throw new Error("Cannot open auth store")
    })
  if (!handle) return {}
  try {
    const stat = await handle.stat()
    if (!stat.isFile() || stat.size > FILE_LIMIT) throw new Error("Auth store must be a regular file of at most 1 MiB")
    const buffer = Buffer.alloc(FILE_LIMIT + 1)
    let size = 0
    while (size < buffer.length) {
      const result = await handle.read(buffer, size, buffer.length - size, null)
      if (!result.bytesRead) break
      size += result.bytesRead
    }
    if (size > FILE_LIMIT) throw new Error("Auth data exceeds 1 MiB")
    return parseAuth(new TextDecoder("utf-8", { fatal: true }).decode(buffer.subarray(0, size)))
  } finally {
    await handle.close()
  }
}

export function importedProviders(data: RawAuth): string[] {
  const value = data[LEGACY_IMPORTED]
  if (value === undefined) return []
  if (!Array.isArray(value) || !value.every((entry) => typeof entry === "string")) {
    throw new Error("Invalid auth migration metadata")
  }
  return [...new Set(value.map(canonicalProvider))]
}

// The stable lock inode is shared with native execution.rs. Never unlink it.
// Callbacks must not nest withAuthLock, and must finish all writes before returning.
export async function withAuthLock<T>(callback: (store: LockedAuthStore) => Promise<T>): Promise<T> {
  const flock = (await (locking ??= loadFlock())).symbols.flock
  const file = authPath()
  await fs.mkdir(path.dirname(file), { recursive: true, mode: 0o700 })
  await fs.chmod(path.dirname(file), 0o700)
  const handle = await fs.open(
    file + ".lock",
    constants.O_CREAT | constants.O_RDWR | constants.O_NOFOLLOW | constants.O_NONBLOCK,
    0o600,
  )
  try {
    if (!(await handle.stat()).isFile()) throw new Error("Auth lock must be a regular file")
    await handle.chmod(0o600)
    const deadline = performance.now() + 25_000
    while (flock(handle.fd, 2 | 4) !== 0) {
      if (performance.now() >= deadline) throw new Error("Timed out waiting for auth store lock")
      await Bun.sleep(25)
    }
    const write = async (data: RawAuth) => {
      const content = JSON.stringify(data, null, 2)
      parseAuth(content)
      const temporary = file + "." + randomUUID() + ".tmp"
      try {
        const output = await fs.open(
          temporary,
          constants.O_CREAT | constants.O_EXCL | constants.O_WRONLY | constants.O_NOFOLLOW,
          0o600,
        )
        try {
          await output.writeFile(content)
          await output.sync()
        } finally {
          await output.close()
        }
        await readRaw(file)
        await fs.rename(temporary, file)
        const directory = await fs.open(path.dirname(file), constants.O_RDONLY)
        try {
          await directory.sync()
        } finally {
          await directory.close()
        }
      } finally {
        await fs.rm(temporary, { force: true })
      }
    }
    const read = async () => {
      const data = await readRaw(file)
      const imported = new Set(importedProviders(data))
      if (path.join(Global.Path.data, "auth.json") === file) return data
      const legacy = await readRaw(path.join(Global.Path.data, "auth.json")).catch((): RawAuth => {
        console.warn("Legacy auth store could not be imported; canonical credentials were preserved")
        return {}
      })
      let changed = false
      let migrated = false
      // Select the same preferred spelling as ordinary reads before importing.
      for (const norm of [...new Set(Object.keys(legacy).map(canonicalProvider))].sort()) {
        const value = legacy[providerKey(legacy, norm)!]
        if (
          !norm ||
          norm.startsWith("_djinn_") ||
          imported.has(norm) ||
          Option.isNone(Schema.decodeUnknownOption(Info)(value))
        )
          continue
        if (providerKey(data, norm) === undefined) {
          Object.defineProperty(data, norm, { value, enumerable: true, configurable: true, writable: true })
          migrated = true
        }
        imported.add(norm)
        changed = true
      }
      if (changed) {
        data[LEGACY_IMPORTED] = [...imported]
        await write(data)
      }
      if (migrated)
        console.warn("Imported legacy provider credentials into the Djinn auth store; legacy data was not modified")
      return data
    }
    return await callback({ read, write })
  } finally {
    // close releases flock even if the callback throws; process death does likewise.
    await handle.close()
  }
}
