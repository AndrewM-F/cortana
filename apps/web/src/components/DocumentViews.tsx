import { ListRow } from '@adea-ai/ui/components/composites/list-row'
import { createToastNotice } from '@adea-ai/ui/lib/toast-notice'
import { BookOpen, FileText, Link2, Network, Star } from '@lucide/solid'
import { createEffect, createMemo, createSignal, For, Loading, Show, lazy } from 'solid-js'
import type { JSX } from '@solidjs/web'
import {
  Accordion,
  AccordionContent,
  AccordionItem,
  AccordionTrigger,
} from '@adea-ai/ui/components/ui/accordion'
import { cn } from '@adea-ai/ui/lib/utils'

import { createLatestAction } from '@adea-ai/ui/lib/async-action'
import { writeClipboardText } from '@adea-ai/ui/lib/clipboard'
import { createExternalLinkOpener } from '@adea-ai/ui/lib/external-link'
import { isDesktopApp, openDesktopUrl } from '../api/api'
import { isFavoriteDocument, toggleFavoriteDocument } from '../preferences/favoriteDocuments'
import { safeSourceLink } from '../sourceLinks'
import { Badge } from '@adea-ai/ui/components/ui/badge'
import { ActionButton } from '@adea-ai/ui/components/composites/action-button'
import type { BrainDocument, Evidence } from '../types'
import { Heading, Text } from '@adea-ai/ui/components/ui/typography'
import {
  Breadcrumb,
  BreadcrumbItem,
  BreadcrumbList,
  BreadcrumbPage,
  BreadcrumbSeparator,
} from '@adea-ai/ui/components/ui/breadcrumb'
import { PanelActions, PanelHeader } from '@adea-ai/ui/components/layout/panel'
import { Separator } from '@adea-ai/ui/components/ui/separator'
import { ScrollArea } from '@adea-ai/ui/components/ui/scroll-area'
import { PropertyList, PropertyTerm, PropertyValue } from '@adea-ai/ui/components/composites/stat'

import { evidenceDocumentId } from './evidenceDocument'

const DocumentChunks = lazy(() => import('./DocumentChunks'))

async function openSourceLink(href: string): Promise<void> {
  if (!safeSourceLink(href, { allowLocalFile: true })) throw new Error('unsafe source link')
  // Desktop URL policy is enforced natively. A failure is reported, never retried
  // in a renderer window, which could bypass the configured-root check for file links.
  await openDesktopUrl(href)
}

/** Opens source links through the desktop shell; the browser follows the anchor itself. */
function createSourceLinkOpener() {
  return createExternalLinkOpener({
    open: () => (isDesktopApp ? openSourceLink : undefined),
    failure: 'Cortana could not open the original source.',
  })
}

function SourceLinkError() {
  createToastNotice(
    () =>
      'Cortana could not open the original source. Check that the source app is installed and try again.',
    { persistent: true }
  )
  return null
}

/** The favorite toggle and the original-source link both document views carry. */
function DocumentActions(props: {
  id: string
  uri?: string | null
  opener: ReturnType<typeof createSourceLinkOpener>
}) {
  // Follows the stored flag for each document; a toggle overrides it until the id changes.
  const [favorite, setFavorite] = createSignal(() => isFavoriteDocument(props.id))
  const sourceHref = () =>
    props.uri ? safeSourceLink(props.uri, { allowLocalFile: isDesktopApp }) : null
  return (
    <>
      <ActionButton
        variant="ghost"
        size="icon-sm"
        type="button"
        aria-label={favorite() ? 'Remove favorite' : 'Add favorite'}
        aria-pressed={favorite() ? 'true' : 'false'}
        tooltip={favorite() ? 'Remove favorite' : 'Add favorite'}
        onClick={() => setFavorite(toggleFavoriteDocument(props.id))}
      >
        <Star fill={favorite() ? 'currentColor' : 'none'} aria-hidden="true" />
      </ActionButton>
      <Show when={sourceHref()}>
        {(href) => (
          <ActionButton
            as="a"
            variant="ghost"
            size="icon-sm"
            tooltip="Open original source"
            href={href()}
            target={isDesktopApp ? undefined : '_blank'}
            rel={isDesktopApp ? undefined : 'noreferrer'}
            aria-label="Open original source"
            onClick={(event: MouseEvent) => props.opener.onClick(href())(event)}
          >
            <Link2 aria-hidden="true" />
          </ActionButton>
        )}
      </Show>
    </>
  )
}

export function BrainDocumentView(props: {
  document: BrainDocument
  citedChunk?: string
  /** The next document is loading; this one is about to be replaced. */
  busy?: boolean
  onSelectDocument: (id: string) => void
}) {
  const sourceOpener = createSourceLinkOpener()
  const [copyStatus, setCopyStatus] = createSignal('')
  const latestCopy = createLatestAction()

  // Another document drops the previous one's copy and open feedback.
  createEffect(
    () => props.document.id,
    () => {
      latestCopy.invalidate()
      sourceOpener.reset()
      setCopyStatus('')
    },
    { defer: true }
  )

  // Revalidation can replace the document object without changing its text.
  const content = createMemo(() => props.document.content)
  const metadata = createMemo(() => {
    const values = props.document.metadata
    return Object.keys(values)
      .slice(0, 24)
      .map((key) => [key, values[key]] as const)
  })
  const copyDocumentValue = async (value: string, success: string) => {
    setCopyStatus('')
    const outcome = await latestCopy.run(() => writeClipboardText(value))
    if (outcome.status === 'done') setCopyStatus(success)
    else if (outcome.status === 'failed') setCopyStatus('Copy failed. Select the text and copy it.')
  }
  return (
    <article
      class={cn('document canonical-document transition-opacity delay-150', {
        'opacity-60': props.busy,
      })}
      aria-busy={props.busy ? 'true' : undefined}
    >
      <DocumentPathBar
        segments={['Brain', props.document.project, props.document.source]}
        title={props.document.title}
      >
        <DocumentActions id={props.document.id} uri={props.document.uri} opener={sourceOpener} />
      </DocumentPathBar>
      <Show when={sourceOpener.error()}>
        <SourceLinkError />
      </Show>
      <div class="document-grid">
        <div>
          <div class="flex flex-col gap-2">
            <Heading size="title">{props.document.title}</Heading>
            <Text variant="caption" tone="muted" as="p">
              {props.document.project} · {props.document.source} ·{' '}
              {new Date(props.document.updated_at).toLocaleString()} · {props.document.chunk_count}{' '}
              indexed chunks
            </Text>
          </div>
          <div class="document-labels" aria-label="Document security and provenance">
            <Badge variant="outline">Workspace: {props.document.project}</Badge>
            <Badge variant="outline" class="max-w-full">
              <span class="truncate">Source ID: {props.document.source_id}</span>
            </Badge>
            <For each={props.document.acl.length ? props.document.acl : ['public']}>
              {(label) => <Badge variant="outline">ACL: {label}</Badge>}
            </For>
          </div>
          <div class="document-copy-actions" role="group" aria-label="Document copy actions">
            <ActionButton
              tooltip="Copy content"
              variant="ghost"
              size="sm"
              onClick={() =>
                void copyDocumentValue(props.document.content, 'Canonical content copied.')
              }
            >
              Copy content
            </ActionButton>
            <ActionButton
              tooltip="Copy citation"
              variant="ghost"
              size="sm"
              onClick={() =>
                void copyDocumentValue(
                  `${props.document.title} — ${props.document.source}:${props.document.source_id} (${props.document.updated_at})${props.document.uri ? ` ${props.document.uri}` : ''}`,
                  'Citation copied.'
                )
              }
            >
              Copy citation
            </ActionButton>
            <span role="status" aria-live="polite" class="document-copy-status">
              {copyStatus()}
            </span>
          </div>
          <Separator class="my-6" />
          <div class="canonical-content">
            <For each={content().split(/\n{2,}/)}>
              {(paragraph) => <Text dir="auto">{paragraph}</Text>}
            </For>
          </div>
          <Show when={props.document.truncated}>
            <Text as="p" tone="muted">
              This unusually large document was safely truncated at the desktop display limit. Open
              the original source for the complete content.
            </Text>
          </Show>
          <Show when={props.document.chunk_count > 0}>
            <Loading fallback={<p role="status">Loading chunk explorer…</p>}>
              <DocumentChunks
                id={props.document.id}
                updatedAt={props.document.updated_at}
                citedChunk={props.citedChunk}
              />
            </Loading>
          </Show>
          <Show when={props.document.backlinks.length > 0 || props.document.surrounding.length > 0}>
            <div class="document-relations">
              <Show when={props.document.backlinks.length > 0}>
                <section class="flex min-w-0 flex-col gap-1">
                  <Heading as="h2" size="subsection">
                    Backlinks
                  </Heading>
                  <For each={props.document.backlinks}>
                    {(related) => (
                      <ListRow
                        as="button"
                        tooltip={`Open related document: ${related.title}`}
                        onClick={() => props.onSelectDocument(related.id)}
                        leading={<Link2 size={14} aria-hidden="true" />}
                        trailing={related.source}
                        class="w-full text-left"
                      >
                        {related.title}
                      </ListRow>
                    )}
                  </For>
                </section>
              </Show>
              <Show when={props.document.surrounding.length > 0}>
                <section class="flex min-w-0 flex-col gap-1">
                  <Heading as="h2" size="subsection">
                    Surrounding documents
                  </Heading>
                  <For each={props.document.surrounding}>
                    {(related) => (
                      <ListRow
                        as="button"
                        tooltip={`Open related document: ${related.title}`}
                        onClick={() => props.onSelectDocument(related.id)}
                        leading={<FileText size={14} aria-hidden="true" />}
                        trailing={new Date(related.updated_at).toLocaleDateString()}
                        class="w-full text-left"
                      >
                        {related.title}
                      </ListRow>
                    )}
                  </For>
                </section>
              </Show>
            </div>
          </Show>
        </div>
        <aside class="document-outline">
          <Text variant="label" as="p">
            Indexed document
          </Text>
          <Text variant="caption" tone="muted" as="p">
            {props.document.content_chars.toLocaleString()} characters
          </Text>
          <Text variant="caption" tone="muted" as="p">
            {props.document.chunk_count.toLocaleString()} retrieval chunks
          </Text>
          <Text variant="caption" tone="muted" as="p">
            {props.document.source}
          </Text>
          <Text variant="caption" tone="muted" as="p" title={props.document.source_id}>
            {props.document.source_id}
          </Text>
          <Show when={metadata().length > 0}>
            <Accordion collapsible class="document-metadata">
              <AccordionItem value="details">
                <AccordionTrigger>Metadata ({metadata().length})</AccordionTrigger>
                <AccordionContent>
                  <ScrollArea class="max-h-65" aria-label="Document metadata">
                    <PropertyList class="grid-cols-1">
                      <For each={metadata()}>
                        {([key, value]) => (
                          <>
                            <PropertyTerm>{key}</PropertyTerm>
                            <PropertyValue>{formatMetadata(value)}</PropertyValue>
                          </>
                        )}
                      </For>
                    </PropertyList>
                  </ScrollArea>
                </AccordionContent>
              </AccordionItem>
            </Accordion>
          </Show>
          <BookOpen size={56} class="document-outline-icon" aria-hidden="true" />
          <Text variant="caption" tone="muted" as="p" class="document-outline-note">
            Canonical content protected by workspace ACLs
          </Text>
        </aside>
      </div>
    </article>
  )
}

function DocumentPathBar(props: { segments: string[]; title: string; children: JSX.Element }) {
  return (
    <PanelHeader>
      <Breadcrumb aria-label="Document path" class="min-w-0 flex-1">
        <BreadcrumbList class="flex-nowrap">
          <For each={props.segments}>
            {(segment) => (
              <>
                <BreadcrumbItem class="max-[780px]:hidden">{segment}</BreadcrumbItem>
                <BreadcrumbSeparator class="max-[780px]:hidden" />
              </>
            )}
          </For>
          <BreadcrumbItem class="min-w-0">
            <BreadcrumbPage class="min-w-0">
              <span class="block truncate">{props.title}</span>
            </BreadcrumbPage>
          </BreadcrumbItem>
        </BreadcrumbList>
      </Breadcrumb>
      <PanelActions>{props.children}</PanelActions>
    </PanelHeader>
  )
}

function formatMetadata(value: unknown) {
  if (value === null) return 'null'
  if (typeof value === 'string') return value
  if (typeof value === 'number' || typeof value === 'boolean') return String(value)
  const serialized = JSON.stringify(value)
  return serialized.length > 300 ? `${serialized.slice(0, 297)}…` : serialized
}

export function DocumentView(props: {
  active: Evidence
  evidence: Evidence[]
  onSelect: (index: number) => void
  onSelectDocument: (id: string) => void
}) {
  const sourceOpener = createSourceLinkOpener()

  const content = createMemo(() => props.active.content)

  // Another passage drops the previous one's open feedback.
  createEffect(
    () => props.active.chunk_id,
    () => {
      sourceOpener.reset()
    },
    { defer: true }
  )

  return (
    <article class="document">
      <DocumentPathBar segments={['Brain', props.active.source]} title={props.active.title}>
        <DocumentActions id={props.active.chunk_id} uri={props.active.uri} opener={sourceOpener} />
      </DocumentPathBar>
      <div class="document-grid">
        <div>
          <div class="flex flex-col gap-2">
            <Heading size="title">{props.active.title}</Heading>
            <Text variant="caption" tone="muted" as="p">
              Retrieved from {props.active.source} ·{' '}
              {new Date(props.active.updated_at).toLocaleString()}
            </Text>
          </div>
          <Separator class="my-6" />
          <div id="passage" class="canonical-content">
            <For keyed={false} each={content().split(/\n{2,}/)}>
              {(paragraph) => <Text dir="auto">{paragraph()}</Text>}
            </For>
          </div>
          <Show when={evidenceDocumentId(props.active)}>
            {(id) => (
              <ActionButton
                size="sm"
                variant="secondary"
                tooltip="Open this cited passage in its indexed document"
                onClick={() => props.onSelectDocument(id())}
              >
                Open indexed document
              </ActionButton>
            )}
          </Show>
          <div id="related" class="evidence-footer">
            <Heading as="h2" size="subsection">
              Related evidence
            </Heading>
            <div class="evidence-footer-list">
              <For each={props.evidence.slice(0, 6)}>
                {(item, index) => (
                  <ListRow
                    as="button"
                    type="button"
                    tooltip={`Inspect retrieved evidence: ${item.title}`}
                    onClick={() => props.onSelect(index())}
                    leading={<span>{index() + 1}</span>}
                    class="w-full text-left"
                  >
                    {item.title}
                  </ListRow>
                )}
              </For>
            </div>
          </div>
        </div>
        <aside class="document-outline">
          <Text variant="label" as="p">
            In this evidence
          </Text>
          <div class="flex flex-col items-start gap-1">
            <ActionButton
              as="a"
              variant="link"
              size="xs"
              href="#passage"
              tooltip="Jump to the retrieved passage in this evidence."
              class="justify-start"
            >
              Retrieved passage
            </ActionButton>
            <ActionButton
              as="a"
              variant="link"
              size="xs"
              href="#related"
              tooltip="Jump to related evidence for this result."
              class="justify-start"
            >
              Related evidence
            </ActionButton>
          </div>
          <Network size={56} class="document-outline-icon" aria-hidden="true" />
          <Text variant="caption" tone="muted" as="p" class="document-outline-note">
            {props.evidence.length} linked results
          </Text>
        </aside>
      </div>
      <Show when={sourceOpener.error()}>
        <SourceLinkError />
      </Show>
    </article>
  )
}
