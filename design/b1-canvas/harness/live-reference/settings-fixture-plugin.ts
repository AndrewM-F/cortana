// Opt-in development-only synthetic Settings data; no native services or credentials.
export function settingsFixturePlugin() {
  const settingsMarker =
    '  return { settings, readiness, readinessActivity, serviceActivity, installerJob, update }'
  const jobsMarker = '  const [jobs, setJobs] = createStore<DesktopSourceJob[]>([])'
  const fixture =
    '(globalThis as typeof globalThis & { b1SettingsFixture?: string }).b1SettingsFixture'
  return {
    name: 'b1-live-settings-fixture',
    apply: 'serve',
    enforce: 'pre',
    transform(code, id) {
      const path = id.split('?')[0]
      if (path.endsWith('/apps/web/src/api/settingsApi.ts')) {
        const channelsMarker =
          'export async function listDesktopDiscordChannels(source: string): Promise<DiscordChannelList> {'
        const modelsMarker = '): Promise<ProviderModelList> {\n  if (!isDesktopApp)'
        const importMarker = "} from './api'\n"
        if (code.split(importMarker).length !== 2)
          throw new Error('Settings import fixture boundary changed')
        if (code.split(channelsMarker).length !== 2)
          throw new Error('Discord fixture boundary changed')
        if (code.split(modelsMarker).length !== 2)
          throw new Error('Provider fixture boundary changed')
        return {
          code: code
            .replace(importMarker, `  isDemoMode,\n${importMarker}`)
            .replace(
              channelsMarker,
              `${channelsMarker}\n  if (isDemoMode && ${fixture} === 'sources-discord') return { truncated: false, guilds: [{ id: '100000000000000001', name: 'Synthetic server', truncated: false, channels: [{ id: '100000000000000002', name: 'synthetic-release', kind: 'text' }] }] }`
            )
            .replace(
              modelsMarker,
              `): Promise<ProviderModelList> {\n  if (isDemoMode && ${fixture} === 'query-refresh') await new Promise<void>(() => {})\n  if (isDemoMode && ${fixture} === 'embedding-error') throw new Error('Synthetic model refresh failure')\n  if (isDemoMode && ${fixture} === 'embedding-models') return { kind, provider: 'http://127.0.0.1:6999/v1', truncated: false, models: [{ id: 'synthetic-embedding-model', object: 'model', owned_by: 'fixture', created: 0, capabilities: null }] }\n  if (!isDesktopApp)`
            ),
          map: null,
        }
      }
      if (path.endsWith('/apps/web/src/demo/demoDesktop.ts')) {
        if (code.split(settingsMarker).length !== 2)
          throw new Error('Settings fixture boundary changed')
        const replacement = `  const b1Fixture = ${fixture}
  const b1Source = demoDesktopSettings.sources[0]
  if (b1Fixture === 'sources-empty') settings = { ...settings, sources: [] }
  if (b1Fixture === 'sources-discord') settings = { ...settings, sources: [{ ...b1Source, name: 'fixture-discord', kind: 'discord', root: null, servers: ['100000000000000001'], channels: ['100000000000000002'], token_env: null }] }
  if (b1Fixture === 'sources-external') settings = { ...settings, sources: [{ ...b1Source, name: 'fixture-external', kind: 'external', root: null, editable: false }] }
  if (b1Fixture === 'sources-legacy') settings = { ...settings, sources: [{ ...b1Source, name: 'fixture-legacy', project: 'legacy', enabled: false }, { ...b1Source, name: 'fixture-external', kind: 'external', root: null, editable: false }] }
${settingsMarker}`
        return { code: code.replace(settingsMarker, replacement), map: null }
      }
      if (path.endsWith('/apps/web/src/sourceJobs.ts')) {
        if (code.split(jobsMarker).length !== 2)
          throw new Error('Source job fixture boundary changed')
        const replacement = `  const [jobs, setJobs] = createStore<DesktopSourceJob[]>(${fixture} === 'sources-job' ? [{ id: 'fixture-job', operation: 'validation', source: 'work-code', kind: 'filesystem', project: 'work', acl: ['work'], status: 'running', summary: 'Synthetic validation running', log: '', started_at_unix_seconds: 1785000000, completed_at_unix_seconds: null, exit_code: null, retryable: false, writes_indexed_data: false, budget: null }] : [])`
        return { code: code.replace(jobsMarker, replacement), map: null }
      }
      return null
    },
  }
}
