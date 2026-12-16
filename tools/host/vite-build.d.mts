export function resolveFontDirectories(paths: string[]): Promise<string[]>
export function vitePathExists(path: string): Promise<boolean>
export function readThemeStylesheet(path: string, id: string): Promise<string>
export function writeClientAssets(
  outputDirectory: string,
  name: string,
  candidate: { readonly assets: readonly { path: string }[] }
): Promise<void>
