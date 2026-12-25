import {
  Accordion,
  AccordionContent,
  AccordionItem,
  AccordionTrigger,
} from '@adea-ai/ui/components/ui/accordion'
import { Badge } from '@adea-ai/ui/components/ui/badge'
import { Card, CardContent } from '@adea-ai/ui/components/ui/card'
import { ListRow } from '@adea-ai/ui/components/composites/list-row'
import { Heading, Text } from '@adea-ai/ui/components/ui/typography'
import { createMemo, For, Show } from 'solid-js'
import { answerRetrievalStatus } from '../answerRetrievalStatus'
import { codeRevisionLabel } from '../codeEvidence'
import type { AnswerResponse, Evidence, ReflectResponse } from '../types'
import { AppIcon } from './AppIcon'
import { ReadAloudButton } from '@adea-ai/app-framework/voice'
import { voiceClient } from '../voice/client'
import { AnswerProvenance } from './AnswerProvenance'

// One entry inside an answer callout: stacked text separated by a rule from the previous entry.
const ANSWER_ENTRY_CLASS =
  'flex flex-col gap-1.5 border-t border-border py-3 first-of-type:border-t-0'

export function ReflectionView(props: { response: ReflectResponse }) {
  const statements = (): Array<{
    text: string
    ids: string[]
    evidenceIds?: string[]
  }> => [
    ...props.response.claims.map((item) => ({
      text: item.text,
      ids: item.supporting_memory_ids,
      evidenceIds: item.supporting_evidence_ids,
    })),
    ...props.response.patterns.map((item) => ({
      text: item.statement,
      ids: item.supporting_memory_ids,
    })),
    ...props.response.tensions.map((item) => ({
      text: item.statement,
      ids: item.supporting_memory_ids,
    })),
    ...props.response.recommendations.map((item) => ({
      text: item.statement,
      ids: item.supporting_memory_ids,
    })),
  ]
  return (
    <article class="answer-view" aria-label="Derived memory reflection">
      <Text variant="overline" class="eyebrow">
        Derived reflection · not canonical memory
      </Text>
      <Heading size="title" class="mb-2">
        {props.response.objective}
      </Heading>
      <Text variant="caption" tone="muted" as="p">
        {props.response.status} · {props.response.provider.selected} · memory revision{' '}
        {props.response.memory_revision}
      </Text>
      <Card class="mt-5.5 mb-7.5">
        <CardContent>
          <div class="flex flex-col gap-3.75">
            <For each={statements()}>
              {(item) => (
                <section class={ANSWER_ENTRY_CLASS}>
                  <Text>{item.text}</Text>
                  <Text variant="caption" tone="muted">
                    Supporting memory: {item.ids.join(', ') || 'none'}
                    {'evidenceIds' in item && item.evidenceIds?.length
                      ? ` · evidence: ${item.evidenceIds.join(', ')}`
                      : ''}
                  </Text>
                </section>
              )}
            </For>
          </div>
        </CardContent>
      </Card>
      <Show when={props.response.chronology.length > 0}>
        <Card role="region" class="mt-7 mb-2" aria-label="Reflection chronology">
          <CardContent>
            <Heading as="h2" size="subsection" class="mb-3">
              Chronology
            </Heading>
            <For each={props.response.chronology}>
              {(item) => (
                <Text>
                  {item.observed_at} · {item.title} · supporting memory {item.memory_id}
                </Text>
              )}
            </For>
          </CardContent>
        </Card>
      </Show>
      <Show when={props.response.proposed_candidates.length > 0}>
        <Card role="region" class="mt-7 mb-2" aria-label="Review-only proposed memories">
          <CardContent>
            <Heading as="h2" size="subsection" class="mb-3">
              Proposed memories requiring approval
            </Heading>
            <For each={props.response.proposed_candidates}>
              {(item) => (
                <article class={ANSWER_ENTRY_CLASS}>
                  <Heading as="h3" size="subsection">
                    {item.title}
                  </Heading>
                  <Text>{item.content}</Text>
                  <Text variant="caption" tone="muted">
                    {item.content_type} · {item.retention_tier} · {item.scope} · support{' '}
                    {item.supporting_memory_ids.join(', ')}
                  </Text>
                </article>
              )}
            </For>
          </CardContent>
        </Card>
      </Show>
      <Text tone="muted" class="lead">
        {props.response.metrics.memories_included} memories included · canonical memory unchanged
      </Text>
    </article>
  )
}

export function AnswerView(props: {
  query: string
  response: AnswerResponse | null
  evidence: Evidence[]
  onSelect: (index: number) => void
}) {
  const retrievalStatus = createMemo(() => answerRetrievalStatus(props.response))
  return (
    <article class="answer-view">
      <Text variant="overline" class="eyebrow">
        <AppIcon size={14} /> Evidence brief
      </Text>
      <Heading size="title">{props.query}</Heading>
      <Show when={props.response}>
        {(response) => (
          <div class="answer-meta">
            <Badge variant="secondary">{response().mode}</Badge>
            <Badge variant="secondary">{retrievalStatus().label}</Badge>
            <Badge variant="secondary">
              {response().cached ? 'cache hit' : `${response().latency_ms} ms`}
            </Badge>
            <Badge variant="secondary">
              {response().plan.queries.length}{' '}
              {response().plan.queries.length === 1 ? 'retrieval' : 'retrievals'}
            </Badge>
          </div>
        )}
      </Show>
      <div class="mt-5.5 mb-7.5 flex flex-col gap-1">
        <Card>
          <CardContent>
            <div class="flex flex-col gap-3.75 whitespace-pre-wrap">
              <For
                each={(props.response?.answer ?? 'Cortana found relevant evidence below.').split(
                  /\n{2,}/
                )}
              >
                {(paragraph) => <Text dir="auto">{paragraph}</Text>}
              </For>
            </div>
          </CardContent>
        </Card>
        <Show when={props.response?.answer?.trim()}>
          {(answer) => (
            <div class="flex justify-end">
              <ReadAloudButton client={voiceClient()} text={answer()} />
            </div>
          )}
        </Show>
      </div>
      <Show when={props.response?.provenance}>
        {(provenance) => (
          <Accordion collapsible class="answer-plan">
            <AccordionItem value="provenance">
              <AccordionTrigger>Query provenance</AccordionTrigger>
              <AccordionContent>
                <AnswerProvenance provenance={provenance()} />
              </AccordionContent>
            </AccordionItem>
          </Accordion>
        )}
      </Show>
      <Show when={props.response && props.response.plan.queries.length > 1}>
        <Accordion collapsible class="answer-plan">
          <AccordionItem value="details">
            <AccordionTrigger>Retrieval plan</AccordionTrigger>
            <AccordionContent>
              <ol>
                <For each={props.response!.plan.queries}>
                  {(plannedQuery) => <li class="answer-plan-query">{plannedQuery}</li>}
                </For>
              </ol>
            </AccordionContent>
          </AccordionItem>
        </Accordion>
      </Show>
      <For each={retrievalStatus().warnings}>
        {(warning) => (
          <Text as="p">
            <Badge variant="warning">Warning</Badge> {warning}
          </Text>
        )}
      </For>
      <For each={retrievalStatus().statuses}>
        {(status) => (
          <Text as="p" tone="muted">
            {status}
          </Text>
        )}
      </For>
      <Text tone="muted" class="lead">
        {props.evidence.length} cited passages
      </Text>
      <Show when={props.response?.memories && props.response.memories.length > 0}>
        <Card role="region" class="mt-7 mb-2" aria-label="Native agent memory">
          <CardContent>
            <Text variant="label" as="p" class="mb-3">
              {props.response!.memories!.length} native memory entries
            </Text>
            <For each={props.response!.memories!.slice(0, 4)}>
              {(memory) => (
                <article class={ANSWER_ENTRY_CLASS}>
                  <Heading as="h2" size="subsection">
                    {memory.title}
                  </Heading>
                  <Text>{memory.content}</Text>
                  <Text variant="caption" tone="muted">
                    {memory.content_type ?? memory.kind} · {memory.retention_tier ?? 'durable'} ·{' '}
                    {memory.scope ?? 'workspace'} · {memory.project} · confidence{' '}
                    {memory.confidence.toFixed(2)}
                    {memory.valid_until
                      ? ` · expires ${new Date(memory.valid_until).toLocaleDateString()}`
                      : ''}
                  </Text>
                </article>
              )}
            </For>
          </CardContent>
        </Card>
      </Show>
      <For each={props.evidence.slice(0, 4)}>
        {(item, index) => (
          <Card class="mb-4">
            <CardContent>
              <h2 class="mb-3">
                <ListRow
                  as="button"
                  type="button"
                  tooltip={`Inspect cited passage ${index() + 1}: ${item.title}`}
                  onClick={() => props.onSelect(index())}
                  leading={<span>[{index() + 1}]</span>}
                  class="w-full text-left"
                >
                  {item.title}
                </ListRow>
              </h2>
              <Text>{item.content}</Text>
            </CardContent>
          </Card>
        )}
      </For>
      <Text variant="caption" tone="muted" as="p">
        {props.response?.mode === 'synthesized'
          ? 'Synthesized from the cited passages.'
          : 'Extracted from the cited passages.'}
      </Text>
    </article>
  )
}

export function TimelineView(props: { evidence: Evidence[]; onSelect: (chunkId: string) => void }) {
  return (
    <div class="timeline-view">
      <Heading size="page" class="mb-6">
        Evidence timeline
      </Heading>
      <For
        each={props.evidence.toSorted((left, right) =>
          right.updated_at.localeCompare(left.updated_at)
        )}
      >
        {(item) => (
          <ListRow
            as="button"
            type="button"
            aria-label={`Timeline evidence: ${item.title}`}
            tooltip={`Inspect timeline evidence: ${item.title}`}
            onClick={() => props.onSelect(item.chunk_id)}
            description={codeRevisionLabel(item) ?? item.source}
            trailing={<time>{new Date(item.updated_at).toLocaleDateString()}</time>}
            class="w-full text-left"
          >
            {item.title}
          </ListRow>
        )}
      </For>
    </div>
  )
}
