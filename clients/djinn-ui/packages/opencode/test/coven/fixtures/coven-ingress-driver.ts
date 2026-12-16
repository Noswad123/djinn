// Optional cross-repository harness: real Djinn reporter -> real Coven CLI.
// No provider, UI, production socket, or user configuration is touched.
import { createInterface } from "node:readline"
import { appendFile } from "node:fs/promises"
import { createNativeEventReporter } from "../../../src/coven/native-event-reporter"
import samples from "./native-execution-v2.json"

const args = process.argv.slice(2)
if (args[0] === "capture") {
  const [, coven, socket, trace] = args
  if (!coven || !socket || !trace) throw new Error("missing capture arguments")
  const input = await Bun.stdin.text()
  const result = Bun.spawnSync([coven, "agent", "report-native", "--socket", socket], {
    stdin: Buffer.from(input),
    stdout: "pipe",
    stderr: "pipe",
    timeout: 1500,
  })
  await appendFile(
    trace,
    JSON.stringify({
      sequence: JSON.parse(input).sequence,
      exit: result.exitCode,
      stdout: result.stdout.toString().slice(0, 2048),
      stderr: result.stderr.toString().slice(0, 2048),
    }) + "\n",
  )
  process.exit(result.exitCode ?? 1)
}
const [coven, socket, trace] = args
if (!coven || !socket || !trace) throw new Error("usage: bun coven-ingress-driver.ts ABS_COVEN PRIVATE_SOCKET TRACE")
const reporter = createNativeEventReporter({
  ...process.env,
  KITSUNE_INTEGRATION_REPORT_COMMAND: JSON.stringify([
    process.execPath,
    import.meta.path,
    "capture",
    coven,
    socket,
    trace,
  ]),
})
const root = samples[0]!.session_id
reporter.registerMetadata(root, { id: root })
const waiting = samples[2]!
const steps = [
  samples[0]!,
  samples[1]!,
  { ...waiting, pending: [] },
  waiting,
  { ...waiting, pending: waiting.pending.filter((entry) => entry.kind === "question") },
  { ...waiting, pending: [] },
  samples[3]!,
]
let index = 0
try {
  for await (const line of createInterface({ input: process.stdin })) {
    if (line !== "next" || index >= steps.length) throw new Error("unexpected harness step")
    // These are the same native snapshot fixtures checked against actual reporter
    // output in native-execution.test.ts. Runtime validation projects closed fields.
    const step = steps[index++]!
    reporter.execution(root, step as Parameters<typeof reporter.execution>[1])
  }
  if (index !== steps.length) throw new Error("incomplete harness sequence")
} finally {
  await reporter.dispose()
}
