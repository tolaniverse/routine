// OpenCode V2 plugin: after the agent edits a .rn file, the compiler's errors
// are added to the edit's result, so the agent sees and fixes them at once.
//
// OpenCode V2 has no language-server client yet (2.5 accepts the `lsp` setting
// but starts nothing), so this asks `routine check`, which gives the same
// errors as `routine lsp`.
import { execFile } from "node:child_process"
import { existsSync } from "node:fs"
import { homedir } from "node:os"
import { join, resolve } from "node:path"

// The OpenCode service may run without cargo's folder on its PATH.
const installed = join(homedir(), ".cargo", "bin", "routine")
const routine = existsSync(installed) ? installed : "routine"

const EDITS = new Set(["edit", "write", "patch", "apply_patch"])

/** The compiler's errors, "" if there are none, undefined if it can't run. */
function check(file: string): Promise<string | undefined> {
  return new Promise((done) => {
    execFile(routine, ["check", file], { timeout: 5000 }, (failure, _out, errors) => {
      if (!failure) return done("")
      done(failure.code === 1 ? errors.trim() : undefined)
    })
  })
}

export default {
  id: "routine",
  async setup(ctx: any) {
    const base: string = ctx.location?.directory ?? process.cwd()
    await ctx.tool.hook("execute.after", async (event: any) => {
      if (event.status !== "completed" || !EDITS.has(event.tool)) return
      const changed: string[] = (event.result?.metadata?.files ?? []).map((f: any) => f.file)
      const files = new Set([event.input?.path, ...changed].filter((f) => f?.endsWith(".rn")).map((f) => resolve(base, f)))
      for (const file of files) {
        const errors = await check(file)
        if (!errors) continue
        const text = `The Routine compiler reports errors in ${file}:\n${errors}`
        event.result = {
          ...event.result,
          output: `${event.result.output ?? ""}\n\n${text}`,
          content: [...(event.result.content ?? []), { type: "text", text }],
        }
      }
    })
  },
}
