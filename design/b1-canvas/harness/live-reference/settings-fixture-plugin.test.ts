import { test } from 'node:test'
import assert from 'node:assert/strict'
import { settingsFixturePlugin } from './settings-fixture-plugin.ts'

test('settings fixtures are serve-only and reject changed injection boundaries', () => {
  const plugin = settingsFixturePlugin()
  const settings =
    '  return { settings, readiness, readinessActivity, serviceActivity, installerJob, update }'
  const jobs = '  const [jobs, setJobs] = createStore<DesktopSourceJob[]>([])'
  const channels =
    'export async function listDesktopDiscordChannels(source: string): Promise<DiscordChannelList> {'
  const models = '): Promise<ProviderModelList> {\n  if (!isDesktopApp)'
  const imports = "} from './api'\n"
  assert.equal(plugin.apply, 'serve')
  assert.equal(plugin.transform(settings, '/app/unrelated.ts'), null)
  assert.throws(
    () => plugin.transform('changed', '/app/apps/web/src/demo/demoDesktop.ts'),
    /boundary changed/
  )
  assert.throws(
    () => plugin.transform(jobs + jobs, '/app/apps/web/src/sourceJobs.ts'),
    /boundary changed/
  )
  assert.match(
    plugin.transform(settings, '/app/apps/web/src/demo/demoDesktop.ts').code,
    /sources-discord/
  )
  assert.match(
    plugin.transform(jobs, '/app/apps/web/src/sourceJobs.ts').code,
    /Synthetic validation running/
  )
  assert.throws(
    () => plugin.transform(imports + channels + channels, '/app/apps/web/src/api/settingsApi.ts'),
    /boundary changed/
  )
  assert.match(
    plugin.transform(imports + channels + models, '/app/apps/web/src/api/settingsApi.ts').code,
    /isDemoMode/
  )
  assert.match(
    plugin.transform(imports + channels + models, '/app/apps/web/src/api/settingsApi.ts').code,
    /embedding-models/
  )
  assert.match(
    plugin.transform(imports + channels + models, '/app/apps/web/src/api/settingsApi.ts').code,
    /query-refresh/
  )
})
