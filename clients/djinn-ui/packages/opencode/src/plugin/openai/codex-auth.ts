import { createHash } from "node:crypto"
import { providerKey, REFRESH_INFLIGHT, withAuthLock } from "../../auth/store"

export interface OAuthCredential {
  type: "oauth"
  access: string
  refresh: string
  expires: number
  accountId?: string
}

type RequestCredential = OAuthCredential | { type: "api"; key: string }

const login = () => new Error("OpenAI credentials could not be refreshed safely. Run `djinn auth login` and try again.")

export async function refreshOAuth(
  observed: OAuthCredential,
  exchange: (refresh: string, current: OAuthCredential) => Promise<Omit<OAuthCredential, "type">>,
  rejected = false,
): Promise<RequestCredential> {
  // Inline credentials are intentionally nonpersistent. Never exchange a saved token on their behalf.
  if (process.env.OPENCODE_AUTH_CONTENT !== undefined) throw login()
  return withAuthLock(async (store) => {
    const data = await store.read()
    const key = providerKey(data, "openai")
    const current = (key === undefined ? undefined : data[key]) as RequestCredential | undefined
    // A completed login may have changed credential kind while the OAuth request was in flight.
    if (current?.type === "api" && typeof current.key === "string" && current.key) return current
    if (
      current?.type !== "oauth" ||
      typeof current.access !== "string" ||
      typeof current.refresh !== "string" ||
      !current.refresh ||
      !Number.isFinite(current.expires)
    )
      throw login()
    const hash = createHash("sha256").update(current.refresh).digest("hex")
    if (
      REFRESH_INFLIGHT in data &&
      (typeof data[REFRESH_INFLIGHT] !== "string" || !/^[a-f0-9]{64}$/.test(data[REFRESH_INFLIGHT]))
    )
      throw login()
    if (data[REFRESH_INFLIGHT] === hash) throw login()
    if (REFRESH_INFLIGHT in data) {
      delete data[REFRESH_INFLIGHT]
      await store.write(data)
    }
    if (
      current.access &&
      current.expires > Date.now() + 30_000 &&
      (!rejected || current.access !== observed.access || current.refresh !== observed.refresh)
    )
      return current

    data[REFRESH_INFLIGHT] = hash
    await store.write(data)
    const tokens = await exchange(current.refresh, current).catch(() => {
      throw login()
    })
    if (!tokens.access || !tokens.refresh || !Number.isFinite(tokens.expires) || tokens.expires <= Date.now())
      throw login()
    const next = { ...current, ...tokens, type: "oauth" as const }
    data[key!] = next
    // Keep uncertainty durable until the complete rotated pair has been committed.
    await store.write(data)
    delete data[REFRESH_INFLIGHT]
    await store.write(data)
    return next
  })
}

// Only inspect bounded JSON rejections, never SSE/success bodies. Cloning leaves unrelated errors usable.
export async function isExpiredToken(response: Response): Promise<boolean> {
  if (response.status !== 401 || !response.headers.get("content-type")?.includes("application/json")) return false
  const copy = response.clone()
  const reader = copy.body?.getReader()
  if (!reader) return false
  const chunks: Uint8Array[] = []
  let size = 0
  const timer = setTimeout(() => {
    void reader.cancel().catch(() => {})
  }, 1000)
  try {
    while (true) {
      const part = await reader.read()
      if (part.done) break
      size += part.value.byteLength
      if (size > 16_384) return false
      chunks.push(part.value)
    }
    const data = JSON.parse(Buffer.concat(chunks).toString())
    const codes = new Set([
      "token_expired",
      "token_invalidated",
      "access_token_expired",
      "access_token_invalidated",
      "expired_token",
      "invalid_token",
    ])
    return codes.has(data?.error?.code) || codes.has(data?.error?.type)
  } catch {
    return false
  } finally {
    clearTimeout(timer)
    void reader.cancel().catch(() => {})
    reader.releaseLock()
  }
}

export async function fetchWithOAuth(
  input: RequestInfo | URL,
  init: RequestInit | undefined,
  credential: OAuthCredential,
  refresh: (credential: OAuthCredential, rejected?: boolean) => Promise<RequestCredential>,
  send: (
    input: RequestInfo | URL,
    init: RequestInit,
    credential: RequestCredential,
    retry: boolean,
  ) => Promise<Response>,
) {
  const current =
    !credential.access || credential.expires <= Date.now() + 30_000 ? await refresh(credential) : credential
  const headers = new Headers(init?.headers ?? (input instanceof Request ? input.headers : undefined))
  const sendWith = (auth: RequestCredential, retry: boolean) => {
    headers.set("authorization", `Bearer ${auth.type === "oauth" ? auth.access : auth.key}`)
    headers.delete("chatgpt-account-id")
    if (auth.type === "oauth" && auth.accountId) headers.set("chatgpt-account-id", auth.accountId)
    return send(input, { ...init, headers: new Headers(headers) }, auth, retry)
  }
  const response = await sendWith(current, false)
  // Request bodies and streams may already be consumed. Do not attempt to clone/replay them.
  const body = init?.body
  const replayable =
    body == null ||
    typeof body === "string" ||
    body instanceof URLSearchParams ||
    body instanceof Blob ||
    body instanceof ArrayBuffer ||
    ArrayBuffer.isView(body) ||
    body instanceof FormData
  if (current.type !== "oauth" || input instanceof Request || !replayable || !(await isExpiredToken(response)))
    return response
  const next = await refresh(current, true)
  void response.body?.cancel().catch(() => {})
  return sendWith(next, true)
}
