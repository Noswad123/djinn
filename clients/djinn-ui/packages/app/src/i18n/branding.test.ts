import { describe, expect, test } from "bun:test"
import { dict as en } from "./en"

const locales = [
  "en",
  "ar",
  "br",
  "bs",
  "da",
  "de",
  "es",
  "fr",
  "ja",
  "ko",
  "no",
  "pl",
  "ru",
  "uk",
  "th",
  "tr",
  "zh",
  "zht",
]

const appKeys = [
  "provider.connect.apiKey.description",
  "provider.connect.oauth.code.visit.suffix",
  "provider.connect.oauth.auto.visit.suffix",
  "wsl.onboarding.wslNotInstalled.description",
  "wsl.onboarding.wslUnavailable.description",
  "wsl.onboarding.windowsRestartRequired",
  "error.page.report.prefix",
  "app.name.desktop",
  "settings.general.row.language.description",
  "settings.general.row.appearance.description",
  "settings.general.row.colorScheme.description",
  "settings.general.row.theme.description",
  "settings.updates.row.startup.description",
] as const

describe("application branding", () => {
  test.each(locales)("%s distinguishes the app from upstream services and the WSL CLI", async (locale) => {
    const { dict }: { dict: Record<string, string> } = await import(`./${locale}.ts`)

    for (const key of appKeys) {
      expect(dict[key].trim()).not.toBe("")
      expect(dict[key]).not.toContain("OpenCode")
    }
    expect(dict["app.name.desktop"]).toContain("Djinn")

    for (const key of [
      "provider.connect.opencodeZen.line1",
      "dialog.model.unpaid.freeModels.title",
      "dialog.server.description",
      "settings.desktop.wsl.description",
      "toast.update.description",
      "settings.updates.toast.latest.description",
      "wsl.onboarding.step.opencode",
      "wsl.onboarding.installOpencode",
      "wsl.onboarding.updateOpencode",
      "wsl.onboarding.checkingOpencodeIn",
      "wsl.onboarding.opencodeReadyIn",
      "wsl.onboarding.distroStatus.opencodeMissing",
    ]) {
      expect(dict[key]).toContain("OpenCode")
      expect(dict[key]).not.toContain("Djinn")
    }

    expect(dict["provider.connect.opencodeZen.visit.link"]).toBe("opencode.ai/zen")
    expect(dict["sidebar.gettingStarted.line1"]).toContain("OpenCode Zen")
    expect(dict["sidebar.gettingStarted.line1"]).not.toContain("Djinn")
    expect(dict["error.page.report.github"]).toContain("GitHub")
    expect(dict["error.page.report.discord"]).toBeUndefined()
    expect(dict["dialog.plugins.empty"]).toContain("opencode.json")
    expect(dict["error.chain.checkConfig"]).toContain("opencode.json")
    expect(dict["error.chain.mcpFailed"]).not.toMatch(/OpenCode|Djinn/)

    for (const key of [
      ...appKeys,
      "toast.update.description",
      "settings.updates.toast.latest.description",
      "sidebar.gettingStarted.line1",
      "error.chain.mcpFailed",
    ] as const) {
      expect(Array.from(dict[key].matchAll(/{{[^}]+}}/g), (match) => match[0]).sort()).toEqual(
        Array.from(en[key].matchAll(/{{[^}]+}}/g), (match) => match[0]).sort(),
      )
    }
  })

  test("the Djinn error-report recipient matches the actual GitHub link and icon", async () => {
    const source = await Bun.file(new URL("../pages/error.tsx", import.meta.url)).text()
    expect(en["error.page.report.prefix"]).toContain("Djinn")
    expect(en["error.page.report.github"]).toBe("on GitHub")
    expect(source).toContain('onClick={() => platform.openLink("https://github.com/Noswad123/djinn/issues")}')
    expect(source).toContain('language.t("error.page.report.github")')
    expect(source).toContain('<Icon name="github"')
    expect(source).not.toMatch(/desktop-feedback|error\.page\.report\.discord/)
  })

  test("MCP failures suggest configuration and authentication checks", () => {
    expect(en["error.chain.mcpFailed"]).toBe(
      'MCP server "{{name}}" failed. Check the server configuration and authenticate if required.',
    )
  })
})
