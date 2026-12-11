import assert from "node:assert/strict"
import fs from "node:fs/promises"
import path from "node:path"
import { createRequire } from "node:module"
import { Info } from "../../../../clients/djinn-ui/packages/opencode/src/auth/index.ts"
import {
  authPath,
  withAuthLock,
} from "../../../../clients/djinn-ui/packages/opencode/src/auth/store.ts"
import {
  refreshOAuth,
  type OAuthCredential,
} from "../../../../clients/djinn-ui/packages/opencode/src/plugin/openai/codex-auth.ts"

// Resolve Effect from the UI workspace, not from this Cargo fixture's directory.
const { Schema } = createRequire(
  new URL("../../../../clients/djinn-ui/packages/opencode/package.json", import.meta.url),
)("effect")
const [mode, argument, endpoint, ready] = process.argv.slice(2)
assert.equal(authPath(), path.join(process.env.XDG_DATA_HOME!, "djinn", "auth.json"))

let credential: OAuthCredential | undefined
if (mode === "refresh") {
  const url = new URL(endpoint)
  assert.equal(url.hostname, "127.0.0.1")
  assert.equal(url.protocol, "http:")
  const observed = JSON.parse(argument) as OAuthCredential
  Schema.decodeUnknownSync(Info)(observed)
  await fs.writeFile(ready, "ready")
  credential = await refreshOAuth(
    observed,
    async (refresh, current) => {
      const response = await fetch(url, {
        method: "POST",
        body: new URLSearchParams({ grant_type: "refresh_token", refresh_token: refresh, client_id: "fixture" }),
        signal: AbortSignal.timeout(5000),
      })
      assert.equal(response.status, 200)
      const tokens = await response.json()
      return {
        access: tokens.access_token,
        refresh: tokens.refresh_token,
        expires: Date.now() + tokens.expires_in * 1000,
        accountId: current.accountId,
      }
    },
    true,
  )
} else {
  assert.equal(mode, "patch")
  await withAuthLock(async (store) => {
    const data = { ...(await store.read()), ...JSON.parse(argument) }
    Schema.decodeUnknownSync(Info)(data.openai)
    Schema.decodeUnknownSync(Info)(data.other)
    await store.write(data)
  })
}
const data = await withAuthLock((store) => store.read())
Schema.decodeUnknownSync(Info)(data.openai)
Schema.decodeUnknownSync(Info)(data.other)
console.log(JSON.stringify({ path: authPath(), data, credential }))
