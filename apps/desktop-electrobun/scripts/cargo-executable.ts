/**
 * The executable cargo reports for binary `name` in `--message-format=json`
 * output. Taking the path from cargo, rather than assuming
 * `<workspace>/target/<profile>`, follows CARGO_TARGET_DIR, `build.target-dir`
 * and `--target`, so a stale binary in the default directory is never staged.
 */
export function builtExecutable(messages: string, name: string): string {
  let executable: string | undefined
  for (const line of messages.split('\n')) {
    if (!line.startsWith('{')) continue
    const message = JSON.parse(line) as {
      reason?: string
      target?: { name?: string; kind?: string[] }
      executable?: string | null
    }
    if (
      message.reason === 'compiler-artifact' &&
      message.target?.name === name &&
      message.target.kind?.includes('bin') &&
      message.executable
    )
      executable = message.executable
  }
  if (!executable) throw new Error(`cargo reported no executable for ${name}`)
  return executable
}
