import type { KeyObject } from 'node:crypto'
import type { signDiscoveryDescriptors } from '@adea-ai/app-framework/release-descriptor-staging'

type StableSource = {
  config: unknown
  identity: unknown
  release: unknown
  manifest: unknown
  dailyBytes: Map<string, Uint8Array>
}

export function expectedDailyNames(tag: string, daily: readonly { name: string }[]): string[]
export function verifyStableSource(input: StableSource): unknown
export function prepareStableDescriptors(
  input: StableSource & { privateKey: KeyObject }
): ReturnType<typeof signDiscoveryDescriptors>
