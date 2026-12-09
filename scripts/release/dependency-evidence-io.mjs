export function requireEvidence(signal) {
  if (signal?.aborted) throw new Error('Dependency release evidence interrupted')
}

export async function untilInterrupted(operation, signal, cancel = () => {}) {
  requireEvidence(signal)
  if (!signal) return operation()
  let abort
  const stopped = new Promise((_, reject) => {
    abort = () => {
      cancel()
      reject(new Error('Dependency release evidence interrupted'))
    }
    signal.addEventListener('abort', abort, { once: true })
  })
  try {
    return await Promise.race([stopped, operation()])
  } finally {
    signal.removeEventListener('abort', abort)
  }
}

export async function readBounded(response, maxBytes, label, signal) {
  const reader = response.body?.getReader()
  if (!reader) return new Uint8Array()
  const cancel = () => {
    // A stalled stream isn't required to settle its cancellation callback.
    void reader.cancel().catch(() => {})
  }
  const chunks = []
  let length = 0
  try {
    const advertised = Number(response.headers.get('content-length'))
    if (advertised > maxBytes) throw new Error(`${label}: unexpected tarball size ${advertised}`)
    while (true) {
      const { done, value } = await untilInterrupted(() => reader.read(), signal, cancel)
      if (done) break
      length += value.byteLength
      if (length > maxBytes) throw new Error(`${label}: unexpected tarball size ${length}`)
      chunks.push(value)
    }
    requireEvidence(signal)
    return Buffer.concat(chunks, length)
  } catch (error) {
    cancel()
    throw error
  } finally {
    reader.releaseLock()
  }
}
