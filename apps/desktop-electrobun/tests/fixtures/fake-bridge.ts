/**
 * A stand-in for cortana-desktop-bridge that speaks the same line protocol,
 * so host tests run without a cargo build. Commands:
 *   echo -> {ok, value: args}; fail -> {ok: false, error}; crash -> exit 3;
 *   hang -> never replies; pid -> {ok, value: process.pid}.
 */
import { exit, stdout } from 'node:process'

const decoder = new TextDecoder()
let buffer = ''
const write = (reply: unknown) => stdout.write(JSON.stringify(reply) + '\n')
for await (const chunk of Bun.stdin.stream()) {
  buffer += decoder.decode(chunk, { stream: true })
  let newline: number
  while ((newline = buffer.indexOf('\n')) !== -1) {
    const line = buffer.slice(0, newline)
    buffer = buffer.slice(newline + 1)
    const request = JSON.parse(line) as { id: number; command: string; args: unknown }
    switch (request.command) {
      case 'echo':
        write({ id: request.id, ok: true, value: request.args })
        break
      case 'fail':
        write({ id: request.id, ok: false, error: 'settings validation failed' })
        break
      case 'pid':
        write({ id: request.id, ok: true, value: process.pid })
        break
      case 'crash':
        exit(3)
        break
      case 'hang':
        break
      default:
        write({
          id: request.id,
          ok: false,
          error: `unknown desktop bridge command: ${request.command}`,
        })
    }
  }
}
