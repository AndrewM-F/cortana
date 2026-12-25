import { test } from 'node:test'
import assert from 'node:assert/strict'
import { graphFixturePlugin } from './graph-fixture-plugin.ts'

test('fixture modifies only the uniquely identified Graph demo boundary', () => {
  const plugin = graphFixturePlugin()
  assert.equal(plugin.apply, 'serve')
  const marker = '): Promise<BrainGraphPage> {\n  if (isGraphScaleDemoMode) {'
  assert.equal(plugin.transform(marker, '/app/unrelated.ts'), null)
  assert.throws(
    () => plugin.transform('unexpected', '/app/apps/web/src/api/api.ts'),
    /injection point changed/
  )
  assert.throws(
    () => plugin.transform(marker + marker, '/app/apps/web/src/api/api.ts'),
    /injection point changed/
  )
  const code = plugin.transform(marker, '/app/apps/web/src/api/api.ts').code
  assert.match(code, /isDemoMode && cursor/)
  assert.match(code, /fixture === 'delay'/)
  assert.match(code, /fixture === 'failure'/)
})
