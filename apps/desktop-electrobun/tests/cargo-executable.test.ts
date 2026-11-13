import { describe, expect, test } from 'bun:test'
import { builtExecutable } from '../scripts/cargo-executable'

const artifact = (name: string, kind: string[], executable: string | null) =>
  JSON.stringify({ reason: 'compiler-artifact', target: { name, kind }, executable })

describe('builtExecutable', () => {
  test('takes the binary path cargo reports, wherever the target directory is', () => {
    const messages = [
      artifact('cortana', ['lib'], null),
      JSON.stringify({ reason: 'build-script-executed' }),
      artifact('cortana', ['bin'], '/custom/target-dir/x86_64-unknown-linux-gnu/release/cortana'),
      JSON.stringify({ reason: 'build-finished', success: true }),
      '',
    ].join('\n')
    expect(builtExecutable(messages, 'cortana')).toBe(
      '/custom/target-dir/x86_64-unknown-linux-gnu/release/cortana'
    )
  })

  test('fails instead of guessing when cargo reports no executable', () => {
    expect(() => builtExecutable(artifact('other', ['bin'], '/t/other'), 'cortana')).toThrow(
      'cargo reported no executable for cortana'
    )
  })
})
