import { PropertyList, PropertyTerm, PropertyValue } from '@adea-ai/ui/components/composites/stat'
import { Show } from 'solid-js'
import type { AnswerProvenance as Provenance } from '../types'

export function AnswerProvenance(props: { provenance: Provenance }) {
  return (
    <PropertyList class="grid-cols-1" aria-label="Query provenance">
      <PropertyTerm>Answer model</PropertyTerm>
      <PropertyValue class="break-all">{props.provenance.answer_model ?? 'None'}</PropertyValue>
      <Show when={props.provenance.planner_model}>
        {(model) => (
          <>
            <PropertyTerm>Planner model</PropertyTerm>
            <PropertyValue class="break-all">{model()}</PropertyValue>
          </>
        )}
      </Show>
      <PropertyTerm>Runtime</PropertyTerm>
      <PropertyValue class="break-all">{props.provenance.runtime}</PropertyValue>
      <PropertyTerm>Index generation</PropertyTerm>
      <PropertyValue class="break-all">
        {props.provenance.index_generation ?? 'Unavailable'}
      </PropertyValue>
    </PropertyList>
  )
}
