export function requireProtectedManualContext(
  env: Record<string, string | undefined>,
  checkout: string
): void

export function admitExactPromotion(input: {
  request: unknown
  tag: unknown
  pipeline: unknown
  publisher: unknown
  hosted: unknown
  release: unknown
  githubTagSha: unknown
  mostRecentStable: unknown
  newerCandidates: unknown
  now: number
}): {
  tag: string
  sourceSha: string
  workflowSha: string
  runId: string
  runAttempt: 1
}
