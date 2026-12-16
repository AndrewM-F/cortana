import { readHostText } from './operation-effect.mjs'
import { spawn } from 'node:child_process'
import { join } from 'node:path'
import { Effect } from 'effect'
import { hostNative, hostSync, runHostOperation } from './operation-effect.mjs'

/** @typedef {{file: string, text: string}} Input */
/** @typedef {{file: string, line: number, message: string}} Finding */
/** @typedef {{isManifest: (file: string) => boolean, isSource: (file: string) => boolean, checkManifests: (inputs: Input[]) => Finding[], checkSource: (inputs: Input[]) => Finding[]}} PrivacyRules */

/** @param {string} root @param {string} file */
const readInput = (root, file) =>
  hostNative(async (signal) => ({
    file,
    text: await readHostText(join(root, file), signal),
  }))

/** @param {string} root */
function trackedFilesEffect(root) {
  return hostNative(
    (signal) =>
      new Promise((resolve, reject) => {
        // Disabling the optional fsmonitor hook keeps this read-only command's lifetime local to Git.
        const child = spawn('git', ['-c', 'core.fsmonitor=false', 'ls-files', '-z'], {
          cwd: root,
          stdio: ['ignore', 'pipe', 'ignore'],
        })
        /** @type {Buffer[]} */ const chunks = []
        let size = 0
        let failed = false
        /** @type {NodeJS.Timeout | undefined} */ let timer
        const stop = () => {
          failed = true
          child.kill('SIGTERM')
          timer ??= setTimeout(() => child.kill('SIGKILL'), 2000)
        }
        signal.addEventListener('abort', stop, { once: true })
        if (signal.aborted) stop()
        child.stdout.on('data', (/** @type {Buffer} */ chunk) => {
          size += chunk.length
          if (size > 1024 * 1024) stop()
          else chunks.push(chunk)
        })
        child.on('error', () => {
          failed = true
        })
        child.on('close', (code) => {
          if (timer) clearTimeout(timer)
          signal.removeEventListener('abort', stop)
          if (failed || code !== 0) reject(new Error('git ls-files failed'))
          else resolve(Buffer.concat(chunks).toString('utf8').split('\0').filter(Boolean))
        })
      })
  )
}

/** @param {string} root @param {PrivacyRules} rules */
function privacyCheckEffect(root, rules) {
  return Effect.gen(function* () {
    const files = /** @type {string[]} */ (yield* trackedFilesEffect(root))
    const manifests = yield* Effect.forEach(files.filter(rules.isManifest), (file) =>
      readInput(root, file)
    )
    const sources = yield* Effect.forEach(files.filter(rules.isSource), (file) =>
      readInput(root, file)
    )
    return yield* hostSync(() => {
      const findings = [...rules.checkManifests(manifests), ...rules.checkSource(sources)]
      for (const finding of findings)
        console.error(`${finding.file}:${finding.line}: ${finding.message}`)
      if (findings.length) {
        console.error(`check:privacy: ${findings.length} finding(s)`)
        return 1
      }
      console.log(
        `check:privacy: ${sources.length} source files and ${manifests.length} manifests are clean`
      )
      return 0
    })
  })
}

/** @param {string} root @param {PrivacyRules} rules @param {{signal?: AbortSignal}} [options] */
export function runPrivacyCheck(root, rules, options) {
  return runHostOperation(privacyCheckEffect(root, rules), options)
}
