import { beforeEach, expect, test } from 'bun:test'
import { applyWorkspaceRenames, renameWorkspace, savedWorkspaceId } from './workspaceRenames'
import {
  readWorkspaceThemePreference,
  writeWorkspaceThemePreference,
} from './workspaceThemePreference'

beforeEach(() => window.localStorage.clear())

test('a rename typed letter by letter still points at the saved workspace', () => {
  let renames = renameWorkspace({}, 'work', 'work-t')
  renames = renameWorkspace(renames, 'work-t', 'work-two')
  expect(savedWorkspaceId(renames, 'work-two')).toBe('work')
  expect(renameWorkspace(renames, 'work-two', 'work')).toEqual({})
})

test('two workspaces can trade ids, and a rename made during the save is kept', () => {
  writeWorkspaceThemePreference('a', 'nord')
  writeWorkspaceThemePreference('b', 'dracula')
  const submitted = { b: 'a', a: 'b' }
  const left = applyWorkspaceRenames(submitted, { c: 'a', a: 'b' })
  expect(readWorkspaceThemePreference('a')).toBe('dracula')
  expect(readWorkspaceThemePreference('b')).toBe('nord')
  expect(left).toEqual({ c: 'b' })
})
