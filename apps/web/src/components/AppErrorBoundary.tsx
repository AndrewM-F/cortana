import { createEffect, Errored } from 'solid-js'
import type { JSX } from '@solidjs/web'
import { AlertTriangle } from '@lucide/solid'

import { EmptyState } from '@adea-ai/ui/components/ui/empty'

/**
 * Keeps a renderer exception from leaving the desktop window blank. main.tsx
 * wraps the whole app (a renderer chunk that fails to load); App wraps its tree
 * again inside the theme provider so that fallback is drawn with the theme.
 */
export function AppErrorBoundary(props: { detail?: string; children: JSX.Element }) {
  return (
    <Errored
      fallback={(error) => {
        // The error is an accessor; log it from an effect so each error that
        // reaches this boundary is reported once, outside the render.
        createEffect(error, (caught) => {
          console.error('Cortana renderer failed', caught)
        })
        return (
          <main class="flex h-full w-full">
            <EmptyState
              announceAs="alert"
              icon={<AlertTriangle aria-hidden="true" />}
              title="Cortana needs a reload"
              detail={props.detail ?? 'Something went wrong. Your index and settings are safe.'}
              action={() => window.location.reload()}
              actionLabel="Reload workspace"
            />
          </main>
        )
      }}
    >
      {props.children}
    </Errored>
  )
}
