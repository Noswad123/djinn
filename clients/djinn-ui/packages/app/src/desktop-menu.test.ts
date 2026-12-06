import { describe, expect, test } from "bun:test"
import { DESKTOP_MENU } from "./desktop-menu"

describe("desktop menu", () => {
  test("brands the app without relabeling upstream documentation", () => {
    expect(DESKTOP_MENU.find((menu) => menu.id === "app")?.label).toBe("Djinn")
    expect(DESKTOP_MENU.find((menu) => menu.id === "help")?.items).toContainEqual({
      type: "item",
      label: "OpenCode Documentation",
      href: "https://opencode.ai/docs",
    })
    expect(DESKTOP_MENU.find((menu) => menu.id === "help")?.items).toContainEqual({
      type: "item",
      label: "OpenCode Support Forum",
      href: "https://discord.com/invite/opencode",
    })
  })

  test("sends feedback and bug reports to Djinn without upstream issue templates", () => {
    for (const label of ["Share Feedback", "Report a Bug"]) {
      expect(DESKTOP_MENU.find((menu) => menu.id === "help")?.items).toContainEqual({
        type: "item",
        label,
        href: "https://github.com/Noswad123/djinn/issues",
      })
    }
  })

  test("exports logs through the desktop command registry", () => {
    const items = DESKTOP_MENU.flatMap((menu) => menu.items ?? []).filter(
      (item) => item.type === "item" && item.label === "Export Logs...",
    )

    expect(items).toHaveLength(2)
    expect(items.every((item) => item.type === "item" && item.command === "logs.export" && !item.action)).toBe(true)
  })
})
