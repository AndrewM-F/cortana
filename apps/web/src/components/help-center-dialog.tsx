import { ApplicationHelp, type HelpLink, type HelpShortcut } from '@adea-ai/app-framework/app-help'
import { createMemo } from 'solid-js'

import { shortcutLabel } from '../shortcuts'

export type HelpCenterDialogProps = {
  appName?: string
  /** Hands project links to the system browser on desktop shells. */
  openExternal?: (url: string) => Promise<void>
  onClose: () => void
  open: boolean
}

/** The keyboard shortcuts the workspace shell actually binds. */
function workspaceShortcuts(): readonly HelpShortcut[] {
  return [
    { label: 'Open the search menu', keys: [shortcutLabel('MOD'), 'K'] },
    { label: 'Toggle the command palette', keys: [shortcutLabel('MOD'), 'P'] },
    { label: 'Open the document filter', keys: [shortcutLabel('MOD'), '⇧', 'F'] },
    { label: 'Close panels and the palette', keys: ['Esc'] },
  ]
}

const PROJECT_LINKS: readonly HelpLink[] = [
  {
    label: 'GitHub project',
    description: 'Source, releases, and issues.',
    url: 'https://github.com/adea-ai/cortana',
  },
  {
    label: 'Documentation',
    description: 'Architecture, ingestion, query, and operations guides.',
    url: 'https://github.com/adea-ai/cortana/tree/main/docs',
  },
  {
    label: 'Release notes',
    description: 'What changed in every shipped version.',
    url: 'https://github.com/adea-ai/cortana/releases',
  },
]

/** The account menu's Help Center destination: the framework's shared help dialog. */
export function HelpCenterDialog(props: HelpCenterDialogProps) {
  const shortcuts = createMemo(workspaceShortcuts)
  return (
    <ApplicationHelp
      open={props.open}
      onClose={props.onClose}
      appName={props.appName ?? 'Cortana'}
      shortcuts={shortcuts()}
      links={PROJECT_LINKS}
      openExternal={props.openExternal}
    />
  )
}
