/** Narrow declarations for the Electrobun 2.0.5 APIs used by the generated host. */
declare module 'electrobun/bun' {
  import type { NativeWindow, SecureWindowOptions } from '@adea-ai/app-framework/secure-window'
  export class BrowserWindow implements NativeWindow {
    constructor(options: SecureWindowOptions)
    webview: NativeWindow['webview']
    on(event: 'close', handler: () => void): unknown
    close(): unknown
  }
  export const ApplicationMenu: {
    setApplicationMenu(
      menu: import('@adea-ai/app-framework/application-menu').ApplicationMenuItem[]
    ): void
    on(name: 'application-menu-clicked', handler: (event: unknown) => void): void
  }
  export const Utils: {
    paths: { userData: string }
    openExternal(url: string): boolean
    quit(): void
    openFileDialog(options?: {
      startingFolder?: string
      allowedFileTypes?: string
      canChooseFiles?: boolean
      canChooseDirectory?: boolean
      allowsMultipleSelection?: boolean
    }): Promise<string[]>
  }
}

declare module '*.md' {
  const text: string
  export default text
}
