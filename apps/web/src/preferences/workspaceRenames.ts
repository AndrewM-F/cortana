import { moveWorkspaceLogo } from './workspaceLogoStore'
import { moveWorkspaceThemePreference } from './workspaceThemePreference'

/**
 * Workspaces whose id changed in the settings draft: draft id to saved id. A theme and a
 * logo are stored on this device under the saved id, and stay there until the draft is
 * saved, so discarding a rename leaves both alone.
 */
export type WorkspaceRenames = Readonly<Record<string, string>>

export function savedWorkspaceId(renames: WorkspaceRenames, draftId: string): string {
  return Object.hasOwn(renames, draftId) ? renames[draftId] : draftId
}

export function renameWorkspace(
  renames: WorkspaceRenames,
  from: string,
  to: string
): WorkspaceRenames {
  const saved = savedWorkspaceId(renames, from)
  const rest = Object.fromEntries(Object.entries(renames).filter(([draftId]) => draftId !== from))
  return saved === to ? rest : { ...rest, [to]: saved }
}

function move(from: string, to: string) {
  moveWorkspaceThemePreference(from, to)
  moveWorkspaceLogo(from, to)
}

/**
 * Moves the stored themes and logos to the ids that were just saved, and returns the renames
 * made in the draft since that save started.
 */
export function applyWorkspaceRenames(
  submitted: WorkspaceRenames,
  current: WorkspaceRenames
): WorkspaceRenames {
  // Two workspaces may have traded ids, so everything leaves its old id first.
  const moves = Object.entries(submitted).map(([to, from], index) => ({
    from,
    parked: `renaming-${index}`,
    to,
  }))
  for (const { from, parked } of moves) move(from, parked)
  for (const { parked, to } of moves) move(parked, to)

  const nowSavedAs = new Map(moves.map(({ from, to }) => [from, to]))
  return Object.fromEntries(
    Object.entries(current)
      .map(([draftId, saved]) => [draftId, nowSavedAs.get(saved) ?? saved])
      .filter(([draftId, saved]) => draftId !== saved)
  )
}
