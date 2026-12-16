export function runDesktopBuildCommand(
  command: readonly string[],
  options: { cwd: string; env: Readonly<Record<string, string | undefined>> },
  signal?: AbortSignal
): Promise<number>
export function runDesktopBuildCli(
  main: (signal: AbortSignal) => Promise<void>
): Promise<void | undefined>
