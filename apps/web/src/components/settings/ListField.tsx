import type { ComponentProps } from '@solidjs/web'
import { createMemo, createSignal, merge, omit } from 'solid-js'

import { Input } from '@adea-ai/ui/components/ui/input'
import { Textarea } from '@adea-ai/ui/components/ui/textarea'
import { splitList } from './SettingsWorkflowUtils'

type ListValue = {
  values: readonly string[]
  onValues: (values: string[]) => void
  /** Turns the typed text into items. Defaults to one item per comma or line. */
  parse?: (text: string) => string[]
  /** What stands between two items when the list is written out. Defaults to a comma. */
  separator?: string
}

/**
 * The text of a list field while it is typed. Writing the parsed list back into the
 * field drops a separator or a space the moment it is typed, so the typed text stays
 * for as long as it still means the current list; any other change to the list (a
 * chooser, a discard) replaces it.
 */
function listControl(props: ListValue) {
  const [typed, setTyped] = createSignal<string | null>(null)
  const parse = (text: string) => (props.parse ?? splitList)(text)
  const text = createMemo(() => {
    const draft = typed()
    return draft !== null && sameList(parse(draft), props.values)
      ? draft
      : props.values.join(props.separator ?? ', ')
  })
  return merge(omit(props, 'values', 'onValues', 'parse', 'separator'), {
    get value() {
      return text()
    },
    onInput: (event: { currentTarget: { value: string } }) => {
      const next = event.currentTarget.value
      setTyped(next)
      props.onValues(parse(next))
    },
  })
}

const sameList = (left: readonly string[], right: readonly string[]) =>
  left.length === right.length && left.every((item, index) => item === right[index])

export function ListInput(
  props: ListValue & Omit<ComponentProps<typeof Input>, 'value' | 'onInput'>
) {
  return <Input {...listControl(props)} />
}

export function ListTextarea(
  props: ListValue & Omit<ComponentProps<typeof Textarea>, 'value' | 'onInput'>
) {
  return <Textarea {...listControl(props)} />
}
