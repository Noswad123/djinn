import path from "node:path"

// Run from packages/opencode; output belongs in the caller's private test-run directory.
const output = process.argv[2]
if (!output || !path.isAbsolute(output)) throw new Error("usage: bun workspace-tsconfig.ts ABS_OUTPUT_JSON")
const root = path.resolve("../..")
const workspace = await Bun.file(path.join(root, "package.json")).json()
const paths: Record<string, string[]> = {
  "@/*": [path.resolve("src/*")],
  "@test/*": [path.resolve("test/*")],
}
function target(value: unknown): string | undefined {
  if (typeof value === "string") return value
  if (!value || typeof value !== "object") return
  const conditions = value as Record<string, unknown>
  return target(conditions.browser) ?? target(conditions.bun) ?? target(conditions.import) ?? target(conditions.default)
}
for (const pattern of workspace.workspaces.packages) {
  for (const file of new Bun.Glob(pattern + "/package.json").scanSync({ cwd: root, absolute: true })) {
    const pkg = await Bun.file(file).json()
    for (const [key, value] of Object.entries(pkg.exports ?? {})) {
      const destination = target(value)
      if (destination)
        paths[pkg.name + (key === "." ? "" : key.slice(1))] = [path.resolve(path.dirname(file), destination)]
    }
  }
}
await Bun.write(
  output,
  JSON.stringify(
    {
      extends: path.resolve("tsconfig.json"),
      compilerOptions: { paths },
      include: [path.resolve("src/**/*"), path.resolve("test/**/*")],
    },
    null,
    2,
  ),
)
console.log(`Workspace source mappings: ${root}; config: ${output}`)
