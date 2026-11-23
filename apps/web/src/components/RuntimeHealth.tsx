import { Heading, Text } from '@adea-ai/ui/components/ui/typography'
import { Table, TableBody, TableRow, TableCell, TableHead } from '@adea-ai/ui/components/ui/table'
import { createSignal, For, onSettled, Show } from 'solid-js'
import { authorizedFetch, invokeDesktop, isDemoMode, isDesktopApp } from '../api/api'

type RuntimeChild = {
  name: string
  state: string
  model_alias?: string | null
  runtime_binding?: string | null
  rss_mb?: number | null
  gpu_memory_mb?: number | null
  cpu_percent?: number | null
  last_error?: string | null
}

type RuntimeSnapshot = { updated_at_unix_seconds: number; children: RuntimeChild[] }

async function readRuntime(
  after: number | undefined,
  signal: AbortSignal
): Promise<RuntimeSnapshot> {
  if (isDesktopApp) return invokeDesktop('brain_runtime_status', { after: after ?? null }, signal)
  const response = await authorizedFetch(
    after == null ? '/v1/runtime' : `/v1/runtime?after=${after}`,
    {
      signal,
    }
  )
  if (!response.ok) throw new Error('Runtime telemetry unavailable')
  return response.json() as Promise<RuntimeSnapshot>
}

const formatMemory = (value: number | null | undefined) =>
  typeof value === 'number' ? `${value.toLocaleString()} MiB` : 'Unavailable'

export function RuntimeHealth() {
  const [children, setChildren] = createSignal<RuntimeChild[] | null>(
    isDemoMode
      ? [
          {
            name: 'embedding',
            model_alias: 'Qwen3 Embedding',
            runtime_binding: 'demo-runtime-v1',
            state: 'running',
            rss_mb: 512,
            gpu_memory_mb: 384,
            cpu_percent: 12.4,
          },
        ]
      : null
  )
  const [unavailable, setUnavailable] = createSignal(false)

  onSettled(() => {
    if (isDemoMode) return
    const controller = new AbortController()
    const watch = async () => {
      let after: number | undefined
      while (!controller.signal.aborted) {
        const started = Date.now()
        const snapshot = await readRuntime(after, controller.signal)
        if (controller.signal.aborted) return
        if (
          !Number.isSafeInteger(snapshot.updated_at_unix_seconds) ||
          !Array.isArray(snapshot.children)
        ) {
          throw new Error('Malformed runtime telemetry')
        }
        setChildren(snapshot.children)
        if (after === snapshot.updated_at_unix_seconds && Date.now() - started < 1000) return
        after = snapshot.updated_at_unix_seconds
      }
    }
    void watch().catch(() => {
      if (!controller.signal.aborted) setUnavailable(true)
    })
    return () => controller.abort()
  })

  return (
    <section class="flex min-w-0 flex-col gap-3">
      <Heading size="section">Managed runtimes</Heading>
      <Show when={unavailable()}>
        <Text as="p" tone="muted">
          Runtime telemetry unavailable.
        </Text>
      </Show>
      <Show
        when={children()?.length}
        fallback={
          <Show when={!unavailable()}>
            <Text as="p" tone="muted">
              {children() ? 'No supervised runtimes.' : 'Loading runtime telemetry…'}
            </Text>
          </Show>
        }
      >
        <Table aria-label="Runtime health and resource use" class="table-fixed">
          <TableBody>
            <For each={children()}>
              {(child) => (
                <TableRow>
                  <TableHead scope="row">
                    <Text
                      as="span"
                      variant="caption"
                      tone="foreground"
                      class="wrap-anywhere whitespace-normal"
                    >
                      {child.name}
                    </Text>
                  </TableHead>
                  <TableCell class="wrap-anywhere">
                    {child.state} · {child.model_alias ?? 'No model alias'}
                    <Show when={child.runtime_binding}>
                      {(binding) => (
                        <Text as="p" variant="caption">
                          {binding()}
                        </Text>
                      )}
                    </Show>
                    <Text as="p" variant="caption">
                      CPU{' '}
                      {child.cpu_percent == null
                        ? 'Unavailable'
                        : `${child.cpu_percent.toFixed(1)}%`}{' '}
                      · RAM {formatMemory(child.rss_mb)} · GPU memory{' '}
                      {formatMemory(child.gpu_memory_mb)}
                    </Text>
                    <Show when={child.last_error}>
                      {(error) => (
                        <Text as="p" variant="caption">
                          {error()}
                        </Text>
                      )}
                    </Show>
                  </TableCell>
                </TableRow>
              )}
            </For>
          </TableBody>
        </Table>
      </Show>
    </section>
  )
}
