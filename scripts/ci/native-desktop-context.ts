import { createHash } from 'node:crypto'
import {
  constants,
  mkdirSync,
  openSync,
  closeSync,
  fstatSync,
  readFileSync,
  readSync,
  writeFileSync,
} from 'node:fs'
import { availableParallelism } from 'node:os'
import { join } from 'node:path'

export const reportPaths = [
  'junit-reports/desktop-core-test.xml',
  'junit-reports/desktop-services.xml',
] as const
export const contextPath = 'qualification/native-desktop-core-execution.json'
const maxReportBytes = 32 * 1024 * 1024
const shaPattern = /^[a-f0-9]{40}$/
const idPattern = /^[1-9][0-9]{0,15}$/
const tagPattern = /^[a-zA-Z0-9_.:/-]{1,128}$/

function artifact(root: string, path: string) {
  const fd = openSync(
    join(root, path),
    constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK
  )
  try {
    const stat = fstatSync(fd)
    if (!stat.isFile() || stat.size < 1 || stat.size > maxReportBytes)
      throw new Error('invalid report size')
    const buffer = Buffer.alloc(stat.size + 1)
    let count = 0
    while (count < buffer.length) {
      const read = readSync(fd, buffer, count, buffer.length - count, null)
      if (read === 0) break
      count += read
    }
    if (count !== stat.size) throw new Error('report changed during capture')
    const bytes = buffer.subarray(0, count)
    return {
      path,
      bytes: bytes.length,
      sha256: createHash('sha256').update(bytes).digest('hex'),
    }
  } finally {
    closeSync(fd)
  }
}

function readLimit(path: string): string | null {
  try {
    const value = readFileSync(path, 'utf8').trim()
    return /^(?:max|[0-9]+)(?: [0-9]+)?$/.test(value) ? value : null
  } catch {
    return null
  }
}

export function captureContext(root: string, env: NodeJS.ProcessEnv, head: string) {
  const sha = env.CI_COMMIT_SHA ?? ''
  const pipeline = env.CI_PIPELINE_ID ?? ''
  const job = env.CI_JOB_ID ?? ''
  const runnerId = env.CI_RUNNER_ID ?? ''
  const arch = env.CI_RUNNER_EXECUTABLE_ARCH ?? ''
  const tier = env.ADEA_RUNNER_SIZE ?? ''
  const tags: unknown = JSON.parse(env.CI_RUNNER_TAGS ?? 'null')
  if (
    env.CI_PROJECT_ID !== '88668306' ||
    env.CI_JOB_NAME !== 'desktop-core-test' ||
    env.CI_COMMIT_REF_NAME !== 'main' ||
    env.CI_COMMIT_REF_PROTECTED !== 'true' ||
    env.CI_PIPELINE_SOURCE !== 'pipeline' ||
    !shaPattern.test(sha) ||
    head !== sha ||
    env.SHADOW_EXPECTED_SHA !== sha ||
    ![pipeline, job, runnerId].every(
      (id) => idPattern.test(id) && Number.isSafeInteger(Number(id))
    ) ||
    !tagPattern.test(arch) ||
    tier !== 'size-medium-plus' ||
    !Array.isArray(tags) ||
    tags.length > 64 ||
    !tags.every((tag) => typeof tag === 'string' && tagPattern.test(tag)) ||
    new Set(tags).size !== tags.length ||
    !tags.includes(tier)
  ) {
    throw new Error('native context identity unavailable')
  }
  const image = env.CI_JOB_IMAGE ?? ''
  return {
    schema: 'adea-native-suite-context-report/v1',
    reuse_authorized: false,
    release_authorized: false,
    project_id: 88668306,
    pipeline_id: Number(pipeline),
    job_id: Number(job),
    sha,
    ref: 'main',
    source: 'pipeline',
    job: 'desktop-core-test',
    runner: { id: runnerId, arch, tier, tags },
    observed: {
      // Claims from this job, not independent hardware evidence or an immutable image identity.
      image_digest: /@sha256:([a-f0-9]{64})$/.exec(image)?.[1] ?? null,
      available_parallelism: availableParallelism(),
      cpu_max: readLimit('/sys/fs/cgroup/cpu.max'),
      memory_max: readLimit('/sys/fs/cgroup/memory.max'),
      concurrency: null,
      cache_state: null,
    },
    reports: reportPaths.map((path) => artifact(root, path)),
  }
}

if (import.meta.main) {
  try {
    const root = process.cwd()
    const head = Bun.spawnSync(['git', 'rev-parse', 'HEAD'])
    if (head.exitCode !== 0) throw new Error('checkout identity unavailable')
    const context = captureContext(root, process.env, head.stdout.toString().trim())
    mkdirSync(join(root, 'qualification'), { recursive: true })
    writeFileSync(join(root, contextPath), JSON.stringify(context) + '\n', {
      flag: 'wx',
      mode: 0o600,
    })
    console.log('native desktop execution context report available (report-only)')
  } catch {
    console.error('native desktop execution context report unavailable (report-only)')
    process.exitCode = 1
  }
}
