import { For, Show, createMemo, createSignal } from 'solid-js'

import { ActionButton } from '@adea-ai/ui/components/composites/action-button'
import {
  CatalogBrowser,
  CatalogDetail,
  CatalogDetailSection,
  type CatalogBrowserEntry,
  type CatalogBrowserGroup,
} from '@adea-ai/ui/components/composites/catalog-browser'
import { SettingsSection } from '@adea-ai/ui/components/composites/settings'
import { StatusChip, type StatusTone } from '@adea-ai/ui/components/ui/status-chip'

import {
  connectorStatuses,
  type ConnectorSourceState,
  type ConnectorState,
  type ConnectorStatus,
} from '../../connectorCatalog'
import type { ConfiguredSourceSummary, DesktopSourceJob, SourceSettings } from '../../types'
import { SourceIcon } from '../sourceIcons'

type Tab = 'all' | ConnectorState

const TABS: { id: Tab; label: string }[] = [
  { id: 'all', label: 'All' },
  { id: 'failing', label: 'Failing' },
  { id: 'installed', label: 'Installed' },
  { id: 'available', label: 'Available' },
]

const STATE_CHIP: Record<ConnectorState, { tone: StatusTone; label: string }> = {
  failing: { tone: 'danger', label: 'Failing' },
  installed: { tone: 'success', label: 'Installed' },
  available: { tone: 'neutral', label: 'Available' },
}

const SOURCE_CHIP: Record<ConnectorSourceState, { tone: StatusTone; label: string }> = {
  failing: { tone: 'danger', label: 'Failing' },
  'needs-sign-in': { tone: 'warning', label: 'Needs sign-in' },
  ok: { tone: 'success', label: 'OK' },
  paused: { tone: 'neutral', label: 'Paused' },
}

// One short line per row: what is wrong, how many sources, or nothing set up.
function rowSummary(status: ConnectorStatus): string {
  const count = status.sources.length
  if (status.state === 'available') return status.manifest.detail
  const failing = status.sources.filter(
    (source) => source.state !== 'ok' && source.state !== 'paused'
  )
  if (failing.length > 0) return `${failing.length} of ${count} need attention`
  return `${count} source${count === 1 ? '' : 's'}`
}

/** Built-in connectors with their install state, backed by the connector manifests. */
export function ConnectorsSection(props: {
  sources: readonly SourceSettings[]
  sourceSummaries?: readonly ConfiguredSourceSummary[]
  sourceJobs?: readonly DesktopSourceJob[]
  onOpenSources: () => void
}) {
  const [tab, setTab] = createSignal<Tab>('all')
  const [query, setQuery] = createSignal('')
  const [selected, setSelected] = createSignal<string | null>(null)
  const statuses = createMemo(() =>
    connectorStatuses(props.sources, props.sourceSummaries, props.sourceJobs)
  )
  const entries = createMemo((): CatalogBrowserEntry<ConnectorStatus>[] =>
    statuses().map((status) => ({
      id: status.manifest.kind,
      value: status,
      name: status.manifest.name,
      description: rowSummary(status),
      category: status.manifest.category,
      publisher: STATE_CHIP[status.state].label,
      // The state rides the row's accent chip, so the shared badge stays off.
      installed: false,
    }))
  )
  const visible = createMemo(() => {
    const needle = query().trim().toLocaleLowerCase()
    return entries().filter(
      (entry) =>
        (tab() === 'all' || entry.value.state === tab()) &&
        (!needle ||
          [entry.name, entry.category, entry.value.manifest.detail].some((field) =>
            field.toLocaleLowerCase().includes(needle)
          ))
    )
  })
  const groups = createMemo((): CatalogBrowserGroup<ConnectorStatus>[] => {
    const byCategory = new Map<string, CatalogBrowserEntry<ConnectorStatus>[]>()
    for (const entry of visible()) {
      const list = byCategory.get(entry.category) ?? []
      list.push(entry)
      byCategory.set(entry.category, list)
    }
    return [...byCategory].map(([label, list]) => ({ id: label, label, entries: list }))
  })
  const counts = createMemo(() => {
    const total = { failing: 0, installed: 0, available: 0 }
    for (const status of statuses()) total[status.state]++
    return total
  })

  return (
    <SettingsSection
      bodyLayout="content"
      title="Connectors"
      description={`${counts().installed} installed · ${counts().failing} failing · ${counts().available} available`}
    >
      <div class="flex h-140 min-h-0 min-w-0 flex-col" data-connector-catalog="">
        <CatalogBrowser
          open
          tabs={TABS}
          tab={tab()}
          tabsLabel="Connector status"
          onTabChange={(next) => {
            setTab(next as Tab)
            setSelected(null)
          }}
          query={query()}
          onQueryChange={setQuery}
          searchLabel="Search connectors"
          searchPlaceholder="Search connectors…"
          resultsRegionLabel="Connectors"
          resultCount={visible().length}
          resultLabel={(count) => `${count} connector${count === 1 ? '' : 's'}`}
          loadingLabel="Loading connectors"
          status="ready"
          catalogError={{ title: 'Connectors unavailable', description: '' }}
          emptyState={{ title: 'No connectors', description: 'Nothing matches this filter.' }}
          groups={groups()}
          entries={entries()}
          selectedId={selected()}
          onSelect={(status) => setSelected(status.manifest.kind)}
          onBack={() => setSelected(null)}
          backLabel="Connectors"
          detailRegionLabel="Connector details"
          installedLabel="Installed"
          showMoreLabel={(_, remaining) => `${remaining} more`}
          showLessLabel="Fewer"
          renderIcon={(status) => <SourceIcon kind={status.manifest.kind} size={20} />}
          renderDetail={(status) => (
            <CatalogDetail
              title={status.manifest.name}
              description={status.manifest.detail}
              category={status.manifest.category}
              publisher="Cortana"
              publishedByLabel={() => 'Built in'}
              leading={<SourceIcon kind={status.manifest.kind} size={28} />}
              status={
                <StatusChip
                  tone={STATE_CHIP[status.state].tone}
                  label={STATE_CHIP[status.state].label}
                />
              }
              action={
                <ActionButton
                  variant={status.state === 'available' ? 'default' : 'secondary'}
                  size="sm"
                  tooltip={
                    status.state === 'available'
                      ? 'Add a source for this connector'
                      : 'Open its sources'
                  }
                  onClick={props.onOpenSources}
                >
                  {status.state === 'available' ? 'Set up' : 'Manage'}
                </ActionButton>
              }
            >
              <Show when={status.sources.length > 0}>
                <CatalogDetailSection title="Sources">
                  <ul class="grid min-w-0 gap-1.5">
                    <For each={status.sources}>
                      {(source) => (
                        <li class="flex min-w-0 flex-wrap items-center gap-2 text-sm">
                          <span class="min-w-0 truncate font-medium">{source.name}</span>
                          <span class="text-muted-foreground min-w-0 truncate text-xs">
                            {source.project}
                          </span>
                          <StatusChip
                            class="ms-auto"
                            tone={SOURCE_CHIP[source.state].tone}
                            label={SOURCE_CHIP[source.state].label}
                            detail={source.error ?? undefined}
                          />
                        </li>
                      )}
                    </For>
                  </ul>
                </CatalogDetailSection>
              </Show>
            </CatalogDetail>
          )}
        />
      </div>
    </SettingsSection>
  )
}
