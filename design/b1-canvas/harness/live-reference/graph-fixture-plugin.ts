// Opt-in development-only transform. No production source or bundle is changed.
export function graphFixturePlugin() {
  const marker = '): Promise<BrainGraphPage> {\n  if (isGraphScaleDemoMode) {'
  return {
    name: 'b1-live-graph-fixture',
    apply: 'serve',
    enforce: 'pre',
    transform(code, id) {
      if (!id.split('?')[0].endsWith('/apps/web/src/api/api.ts')) return null
      if (code.split(marker).length !== 2) throw new Error('Graph fixture injection point changed')
      const replacement = `): Promise<BrainGraphPage> {
  if (isDemoMode && cursor) {
    const fixture = (globalThis as typeof globalThis & { b1GraphFixture?: string }).b1GraphFixture
    if (fixture === 'delay') await new Promise<void>(() => {})
    if (fixture === 'failure') throw new Error('Synthetic graph page failure')
  }
  if (isGraphScaleDemoMode) {`
      return { code: code.replace(marker, replacement), map: null }
    },
  }
}
