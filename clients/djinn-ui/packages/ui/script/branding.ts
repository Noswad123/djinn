// Run with `bun run script/branding.ts`. Requires installed rsvg-convert and ImageMagick.
// Vector sources live in logo.tsx and favicon-v3.svg; no system fonts are needed.
import { mkdirSync, mkdtempSync, rmSync, statfsSync } from "node:fs"
import { homedir } from "node:os"
import { join, resolve } from "node:path"

const root = resolve(import.meta.dir, "..")
const cache = process.env.XDG_CACHE_HOME || join(homedir(), ".cache")
const disk = statfsSync(cache)
if ([0x01021994, 0x858458f6].includes(disk.type) || disk.bavail * disk.bsize < 64 * 1024 * 1024) {
  throw new Error(`Branding generation requires disk-backed ${cache} with at least 64 MiB free`)
}
const runs = join(cache, "agent-test-runs")
mkdirSync(runs, { recursive: true })
const temp = mkdtempSync(join(runs, "djinn-branding-"))
const env = { ...process.env, TMPDIR: temp, MAGICK_TEMPORARY_PATH: temp }

function cleanup() {
  rmSync(temp, { recursive: true, force: true })
  console.log(`Cleaned ${temp}`)
}

process.once("SIGINT", () => {
  cleanup()
  process.exit(130)
})
process.once("SIGTERM", () => {
  cleanup()
  process.exit(143)
})

function run(command: string[]) {
  const result = Bun.spawnSync(command, { env, stdout: "inherit", stderr: "inherit" })
  if (result.exitCode !== 0) throw new Error(`Failed: ${command.join(" ")}`)
}

try {
  const favicon = join(root, "src/assets/favicon")
  const source = await Bun.file(join(favicon, "favicon-v3.svg")).text()
  if (source !== (await Bun.file(join(favicon, "favicon.svg")).text())) {
    throw new Error("Canonical and legacy favicon SVGs must match")
  }
  for (const [size, names] of [
    [96, ["favicon-96x96-v3.png", "favicon-96x96.png"]],
    [180, ["apple-touch-icon-v3.png", "apple-touch-icon.png"]],
    [192, ["web-app-manifest-192x192.png"]],
    [512, ["web-app-manifest-512x512.png"]],
  ] as const) {
    for (const name of names) {
      run([
        "rsvg-convert",
        "-w",
        String(size),
        "-h",
        String(size),
        "-o",
        join(favicon, name),
        join(favicon, "favicon-v3.svg"),
      ])
    }
  }
  for (const name of ["favicon-v3.ico", "favicon.ico"]) {
    run([
      "magick",
      join(favicon, "web-app-manifest-512x512.png"),
      "-define",
      "icon:auto-resize=64,48,32,16",
      join(favicon, name),
    ])
  }

  const logo = await Bun.file(join(root, "src/components/logo.tsx")).text()
  const mark = logo.slice(logo.indexOf("export const Mark"), logo.indexOf("export const Splash"))
  const word = logo.slice(logo.indexOf("export const Logo"))
  const paths = (text: string) => [...text.matchAll(/<path\b[\s\S]*?\/>/g)].map((match) => match[0]).join("\n")
  const artwork = `<svg xmlns="http://www.w3.org/2000/svg" width="1280" height="721" viewBox="0 0 1280 721">
    <rect width="1280" height="721" fill="#0b1525"/>
    <path d="M96 96H1184M96 625H1184" stroke="#245b85" stroke-width="2"/>
    <g transform="translate(512 155) scale(16)">${paths(mark)
      .replaceAll("var(--icon-weak-base)", "#245b85")
      .replaceAll("var(--icon-strong-base)", "#75c9ff")}</g>
    <g transform="translate(406 515) scale(2)" fill="#e6f4ff">${paths(word)}</g>
  </svg>`
  await Bun.write(join(temp, "social.svg"), artwork)
  run(["rsvg-convert", "-o", join(root, "src/assets/images/social-share.png"), join(temp, "social.svg")])
  console.log("Generated Djinn favicon, touch, PWA, and social-share assets")
} finally {
  cleanup()
}
