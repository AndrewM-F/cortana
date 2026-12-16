import type { Effect } from 'effect'
import type { HostOperationFailure } from './operation-effect.mjs'
export const macInstallerOpenScript: string
export function hostedMacInstallerHandoffEffect(
  home: string,
  bundle: string
): Effect.Effect<{ open: string; exitFile: string; env: NodeJS.ProcessEnv }, HostOperationFailure>
export function resolveHostedMacBundle(path: string, signal?: AbortSignal): Promise<string>
