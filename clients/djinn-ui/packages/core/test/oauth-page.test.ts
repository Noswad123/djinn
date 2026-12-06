import { describe, expect, test } from "bun:test"
import { OauthCallbackPage } from "../src/oauth/page"

describe("OauthCallbackPage", () => {
  test("brands every callback state as Djinn without external artwork", () => {
    const pages = [
      OauthCallbackPage.success(),
      OauthCallbackPage.success({ provider: "MCP" }),
      OauthCallbackPage.error("Access denied"),
      OauthCallbackPage.error("Access denied", { provider: "MCP" }),
      OauthCallbackPage.bootstrap({ tokenPath: "/token", provider: "MCP" }),
    ]

    for (const html of pages) {
      expect(html).toContain(" · Djinn</title>")
      expect(html).toContain('aria-label="Djinn" role="img"')
      expect(html).toContain('href="data:image/svg+xml,')
      expect(html).not.toMatch(/OpenCode|opencode\.ai/)
      expect(html).not.toMatch(/(?:src|href)="https?:/)
    }
    expect(pages[0]).toContain("Djinn is now authorized.")
    expect(pages[1]).toContain("Djinn is now connected to MCP.")
    expect(pages[2]).toContain("Close this window and try again from Djinn.")
    expect(pages[3]).toContain("Djinn couldn't finish connecting to MCP.")
    expect(pages[4]).toContain('"Djinn is now connected to "+PROVIDER')
    expect(pages[4]).toContain('"Djinn couldn\'t finish connecting to "+PROVIDER')
  })

  test("preserves escaping and optional auto-close", () => {
    const html = OauthCallbackPage.error(`<script>alert("error")</script>`, { provider: "<MCP>" })
    expect(html).toContain("&lt;script&gt;alert(&quot;error&quot;)&lt;/script&gt;")
    expect(html).toContain("&lt;MCP&gt;")
    expect(html).not.toContain("<script>")
    expect(OauthCallbackPage.success()).toContain("window.close()")
    expect(OauthCallbackPage.success({ autoClose: false })).not.toContain("window.close()")
  })

  test("escapes bootstrap options embedded in the inline script", () => {
    const html = OauthCallbackPage.bootstrap({
      provider: `xAI</script><script>alert("provider")</script>`,
      tokenPath: `/token</script><script>alert("path")</script>`,
    })

    expect(html.match(/<\/script>/g)).toHaveLength(1)
    expect(html).toContain(`xAI\\u003c/script>\\u003cscript>alert(\\\"provider\\\")\\u003c/script>`)
    expect(html).toContain(`/token\\u003c/script>\\u003cscript>alert(\\\"path\\\")\\u003c/script>`)
  })
})
