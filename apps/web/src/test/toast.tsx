import { Toaster } from '@adea-ai/ui/components/ui/toast'
import type { JSX } from '@solidjs/web'
import { render, type RenderOptions } from './render'

export function renderWithToaster(ui: () => JSX.Element, options?: RenderOptions) {
  return render(
    () => (
      <>
        {ui()}
        <Toaster />
      </>
    ),
    options
  )
}

export function toastCards(): HTMLElement[] {
  return [...document.querySelectorAll<HTMLElement>('[data-slot="toast"]')]
}
