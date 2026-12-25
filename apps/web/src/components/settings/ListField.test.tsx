import { afterEach, expect, test } from 'bun:test'
import { createSignal, flush } from 'solid-js'
import userEvent from '@testing-library/user-event'
import { cleanup, render, screen } from '../../test/render'
import { ListInput, ListTextarea } from './ListField'

afterEach(cleanup)

test('separators and spaces survive while a list is typed one key at a time', async () => {
  const user = userEvent.setup()
  const [values, setValues] = createSignal<string[]>([])
  render(() => (
    <ListInput aria-label="Paths" separator=", " values={values()} onValues={setValues} />
  ))
  const input = screen.getByLabelText('Paths') as HTMLInputElement
  await user.type(input, 'my notes, two,three')
  expect(input.value).toBe('my notes, two,three')
  expect(values()).toEqual(['my notes', 'two', 'three'])
})

test('a new line stays in the field, and a change made elsewhere replaces the typed text', async () => {
  const user = userEvent.setup()
  const [values, setValues] = createSignal(['a/b'])
  render(() => (
    <ListTextarea
      aria-label="Repositories"
      separator={'\n'}
      values={values()}
      onValues={setValues}
    />
  ))
  const field = screen.getByLabelText('Repositories') as HTMLTextAreaElement
  await user.type(field, '{Enter}c/d{Enter}')
  expect(field.value).toBe('a/b\nc/d\n')
  expect(values()).toEqual(['a/b', 'c/d'])
  setValues(['c/d'])
  flush()
  expect(field.value).toBe('c/d')
})
