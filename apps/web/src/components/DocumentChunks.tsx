import { createToastNotice } from '@adea-ai/ui/lib/toast-notice'
import { ActionButton } from '@adea-ai/ui/components/composites/action-button'
import { Heading, Text } from '@adea-ai/ui/components/ui/typography'
import { createEffect, createSignal, For, onCleanup, Show } from 'solid-js'
import { authorizedFetch, getDocument, invokeDesktop, isDemoMode, isDesktopApp } from '../api/api'

type Chunk = {
  id: string
  ordinal: number
  content: string
  truncated: boolean
  start_byte: number | null
  end_byte: number | null
  strategy: string | null
  policy_version: string | null
  embedded: boolean
}

type ChunkPage = {
  chunks: Chunk[]
  index_generation: string | null
  revision: string
  next_after: number | null
}

async function getChunks(
  id: string,
  after: number | null,
  focus: string | undefined,
  signal: AbortSignal
): Promise<ChunkPage> {
  if (isDemoMode) {
    const document = await getDocument(id, signal)
    return {
      chunks: [
        {
          id: focus ?? `${id}:0`,
          ordinal: 0,
          content: document.content,
          truncated: false,
          start_byte: 0,
          end_byte: new TextEncoder().encode(document.content).length,
          strategy: 'prose',
          policy_version: 'demo-v1',
          embedded: true,
        },
      ],
      index_generation: 'demo-index-v1',
      revision: id,
      next_after: null,
    }
  }
  if (isDesktopApp)
    return invokeDesktop('brain_document_chunks', { id, after, focus: focus ?? null }, signal)
  const params = new URLSearchParams()
  if (after != null) params.set('after', String(after))
  if (focus) params.set('focus', focus)
  const response = await authorizedFetch(
    `/v1/documents/${encodeURIComponent(id)}/chunks?${params}`,
    { signal }
  )
  if (!response.ok) throw new Error('Unable to read indexed chunks.')
  return response.json() as Promise<ChunkPage>
}

export default function DocumentChunks(props: {
  id: string
  updatedAt: string
  citedChunk?: string
}) {
  const [page, setPage] = createSignal<ChunkPage | null>(null)
  const [error, setError] = createSignal('')
  createToastNotice(error, { persistent: true })
  const [loading, setLoading] = createSignal(false)
  let request: AbortController | undefined
  onCleanup(() => request?.abort())

  async function load(id: string, focus?: string, append = false) {
    request?.abort()
    const controller = new AbortController()
    request = controller
    const current = append ? page() : null
    setLoading(true)
    setError('')
    if (!append) setPage(null)
    try {
      const next = await getChunks(id, current?.next_after ?? null, focus, controller.signal)
      if (controller.signal.aborted) return
      if (!Array.isArray(next.chunks) || typeof next.revision !== 'string') throw new Error()
      if (focus && !next.chunks.some((chunk) => chunk.id === focus)) {
        setError('The cited chunk is no longer in this index.')
      }
      if (
        current &&
        (current.revision !== next.revision || current.index_generation !== next.index_generation)
      ) {
        setPage(null)
        setError('The index changed. Reload the indexed chunks.')
        return
      }
      setPage(current ? { ...next, chunks: [...current.chunks, ...next.chunks] } : next)
    } catch {
      if (!controller.signal.aborted) setError('Unable to read indexed chunks.')
    } finally {
      if (!controller.signal.aborted) setLoading(false)
    }
  }

  createEffect(
    () => [props.id, props.updatedAt, props.citedChunk] as const,
    ([id, , citedChunk]) => {
      if (citedChunk) void load(id, citedChunk)
      else {
        request?.abort()
        setPage(null)
        setError('')
        setLoading(false)
      }
    }
  )

  return (
    <section class="mt-6 flex min-w-0 flex-col items-start gap-3" aria-label="Indexed chunks">
      <Heading as="h2" size="subsection">
        Indexed chunks
      </Heading>
      <Show when={!page()}>
        <ActionButton
          size="sm"
          variant="secondary"
          tooltip="Read the document’s stored retrieval chunks"
          busy={loading()}
          busyLabel="Loading indexed chunks…"
          onClick={() => void load(props.id, props.citedChunk)}
        >
          Show indexed chunks
        </ActionButton>
      </Show>
      <Show when={page()}>
        {(data) => (
          <>
            <Text as="p" variant="caption" class="wrap-anywhere">
              Index generation · {data().index_generation ?? 'Unavailable'}
            </Text>
            <Show when={(data().chunks[0]?.ordinal ?? 0) > 0}>
              <ActionButton
                size="sm"
                variant="secondary"
                tooltip="Start at the beginning of the indexed document"
                disabled={loading()}
                onClick={() => void load(props.id)}
              >
                First chunk
              </ActionButton>
            </Show>
            <Show
              when={data().chunks.length}
              fallback={<Text as="p">This document has no indexed chunks.</Text>}
            >
              <For each={data().chunks}>
                {(chunk) => (
                  <article class="flex w-full min-w-0 flex-col gap-1 border-t border-border pt-3">
                    <Heading as="h3" size="subsection">
                      Chunk {chunk.ordinal + 1}
                      {chunk.id === props.citedChunk ? ' · Cited passage' : ''}
                    </Heading>
                    <Text as="p" variant="caption" tone="muted">
                      {chunk.start_byte != null && chunk.end_byte != null
                        ? `Bytes ${chunk.start_byte}–${chunk.end_byte} · `
                        : 'Byte range unavailable · '}
                      {chunk.strategy && `${chunk.strategy} · `}
                      {chunk.policy_version && `${chunk.policy_version} · `}
                      {chunk.embedded ? 'Indexed vector' : 'No indexed vector'}
                    </Text>
                    <Text as="p" class="wrap-anywhere whitespace-pre-wrap">
                      {chunk.content}
                    </Text>
                    <Show when={chunk.truncated}>
                      <Text as="p" variant="caption">
                        Chunk preview truncated.
                      </Text>
                    </Show>
                  </article>
                )}
              </For>
            </Show>
            <Show when={data().next_after != null}>
              <ActionButton
                size="sm"
                variant="secondary"
                tooltip="Read the next page of stored chunks"
                busy={loading()}
                busyLabel="Loading indexed chunks…"
                onClick={() => void load(props.id, undefined, true)}
              >
                Load more chunks
              </ActionButton>
            </Show>
          </>
        )}
      </Show>
    </section>
  )
}
