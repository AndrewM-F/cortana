type ArchivePin = { name: string; url: string; size_bytes: number; sha256: string }
export type Fetcher = (input: string, init: RequestInit) => Promise<Response>
type Options = {
  signal?: AbortSignal
  fetchArchive?: Fetcher
}

export function stageNativeRuntime(
  output: string,
  pin: ArchivePin,
  options?: Options
): Promise<string>
export function stageNativeRuntime(
  output: string,
  pin: ArchivePin,
  fetcher: Fetcher,
  signal?: AbortSignal
): Promise<string>
import type { Effect } from 'effect'
import type { HostOperationFailure } from './operation-effect.mjs'

export function stageNativeRuntimeEffect(
  output: string,
  pin: ArchivePin,
  options?: Options
): Effect.Effect<string, HostOperationFailure>
