import { readHostText } from './operation-effect.ts'
import { spawn } from 'node:child_process'
import { join } from 'node:path'
import { Effect } from 'effect'
import { hostNative, hostSync, runHostOperation } from './operation-effect.ts'

type Input = { file: string; text: string }
type Finding = { file: string; line: number; message: string }
type PrivacyRules = {
  isManifest: (file: string) => boolean
  isSource: (file: string) => boolean
  checkManifests: (inputs: Input[]) => Finding[]
  checkSource: (inputs: Input[]) => Finding[]
}

const readInput = (root: string, file: string) =>
  hostNative(async (signal) => ({
    file,
    text: await readHostText(join(root, file), signal),
  }))

function trackedFilesEffect(root: string) {
  return hostNative(
    (signal) =>
      new Promise((resolve, reject) => {
        // Disabling the optional fsmonitor hook keeps this read-only command's lifetime local to Git.
        const child = spawn('git', ['-c', 'core.fsmonitor=false', 'ls-files', '-z'], {
          cwd: root,
          stdio: ['ignore', 'pipe', 'ignore'],
        })
        const chunks: Buffer[] = []
        let size = 0
        let failed = false
        let timer: NodeJS.Timeout | undefined
        const stop = () => {
          failed = true
          child.kill('SIGTERM')
          timer ??= setTimeout(() => child.kill('SIGKILL'), 2000)
        }
        signal.addEventListener('abort', stop, { once: true })
        if (signal.aborted) stop()
        child.stdout.on('data', (chunk: Buffer) => {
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

function privacyCheckEffect(root: string, rules: PrivacyRules) {
  return Effect.gen(function* () {
    const files = (yield* trackedFilesEffect(root)) as string[]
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

export function runPrivacyCheck(
  root: string,
  rules: PrivacyRules,
  options?: { signal?: AbortSignal }
) {
  return runHostOperation(privacyCheckEffect(root, rules), options)
}
