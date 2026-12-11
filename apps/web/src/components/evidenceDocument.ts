import { isDemoMode } from '../api/api'
import type { Evidence } from '../types'

/** The indexed document a cited passage belongs to, when its chunk id names one. */
export function evidenceDocumentId(evidence: Evidence) {
  if (isDemoMode) return evidence.chunk_id.replace(/[^a-f0-9]/gi, '').padEnd(16, '0')
  const id = evidence.chunk_id.split(':', 1)[0]
  return id && /^[0-9a-f]{64}$/i.test(id) ? id : null
}
