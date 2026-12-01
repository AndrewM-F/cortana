import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const path = (file) => fileURLToPath(new URL(`../${file}`, import.meta.url))
const read = (file) => readFileSync(path(file), 'utf8')
const config = Bun.YAML.parse(read('.circleci/config.yml'))
const workflow = config.workflows['desktop-release']
const windowsCandidate = '<< pipeline.parameters.windows_exe_candidate >>'
const armCandidate = '<< pipeline.parameters.linux_arm64_candidate >>'
const commitSubject = '<< pipeline.git.commit.subject >>'
const firstWindowsCandidate = {
  equal: ["Merge branch 'fix/cortana-windows-gui-linker' into 'main'", commitSubject],
}
const firstArmCandidate = {
  or: [
    { equal: ["Merge branch 'ci/stage-cortana-linux-arm64-packages' into 'main'", commitSubject] },
    {
      equal: [
        "Merge branch 'test/initialize-cortana-linux-smoke-keyring' into 'main'",
        commitSubject,
      ],
    },
  ],
}
const releaseTag = {
  matches: { pattern: '^v[0-9]+\\.[0-9]+\\.[0-9]+$', value: '<< pipeline.git.tag >>' },
}
const lane = config['job-groups']['desktop-release-lane']
const entry = (name) => lane.jobs.find((job) => name in job)[name]
const commands = (job) =>
  job.steps.flatMap((step) =>
    typeof step === 'string'
      ? []
      : Object.values(step).flatMap((v) => (v?.command ? [v.command] : []))
  )

// GitLab resolves `extends` before it reads a job; the lint API checks the merged result, so these
// assertions read the same merged shape instead of keys a job only inherits.
const mergedJob = (ci, name, seen = []) => {
  const job = ci[name]
  if (!job && name.startsWith('.')) return {}
  assert.ok(job, `no job ${name}`)
  assert.ok(!seen.includes(name), `extends cycle: ${[...seen, name].join(' -> ')}`)
  const parents = job.extends === undefined ? [] : [job.extends].flat()
  const inherited = Object.assign(
    {},
    ...parents.map((parent) => mergedJob(ci, parent, [...seen, name]))
  )
  return { ...inherited, ...job }
}

test('GitLab runs the Linux desktop release lane from a release tag', () => {
  const ci = Bun.YAML.parse(read('.gitlab-ci.yml'))
  // Linux x64 only: the macOS half still runs on CircleCI because its MLX prepare asserts
  // CIRCLECI and writes to a fixed path (scripts/prepare-mlx-release-workspace.sh, mlx-handoff.mjs).
  for (const name of ['desktop-daily-linux', 'desktop-stable']) {
    const job = mergedJob(ci, name)
    assert.equal(job.resource_group, 'cortana-desktop-release', name)
    assert.equal(job.tags[0], 'linux-x64', name)
    assert.ok(
      job.rules.some((rule) => rule.if === '$CI_COMMIT_TAG =~ /^v[0-9]+\\.[0-9]+\\.[0-9]+$/'),
      name
    )
  }
  // The stable promotion waits for the daily but runs whatever it did, so a broken build never
  // holds back a promotion that is already qualified.
  const stable = mergedJob(ci, 'desktop-stable')
  assert.deepEqual(stable.needs, [{ job: 'desktop-daily-linux', artifacts: false, optional: true }])
  assert.equal(stable.rules[0].when, 'always')
  assert.match(ci['desktop-daily-linux'].script.join('\n'), /adea-desktop-release daily/)
  assert.match(stable.script.join('\n'), /adea-desktop-release stable/)
})

test('Windows restores a verified local bundle instead of attempting private SSH checkout', () => {
  const source = config.jobs['windows-source']
  const windows = config.jobs['windows-acceptance']
  assert.deepEqual(source.steps[0], { checkout: { method: 'full' } })
  assert.ok(!windows.steps.some((step) => step === 'checkout' || step.checkout))
  assert.deepEqual(
    source.steps
      .filter((step) => step.persist_to_workspace)
      .map((step) => step.persist_to_workspace.paths),
    [['source.bundle', 'restore.ps1', 'receipt.json']]
  )
  const tags = { tags: { only: '/^v[0-9]+\\.[0-9]+\\.[0-9]+$/' } }
  assert.deepEqual(config.workflows['windows-acceptance'].jobs, [
    { 'windows-source': { filters: tags } },
    { 'windows-acceptance': { requires: ['windows-source'], filters: tags } },
  ])
  // Self-hosted: the persistent Windows 11 x64 host, never a cloud Windows image.
  assert.equal(windows.machine, true)
  assert.equal(windows.resource_class, 'adea-ai/windows')
  assert.ok(!source.context && !windows.context)

  const attach = windows.steps.filter((step) => step.attach_workspace)
  assert.equal(attach.length, 1)
  const restore = windows.steps.findIndex(
    (step) => step.run?.name === 'Restore the verified GitLab source bundle'
  )
  const validate = windows.steps.findIndex(
    (step) => step.run?.name === 'Validate Windows runtime and stable desktop package'
  )
  assert.ok(windows.steps.indexOf(attach[0]) < restore && restore < validate)
  const restoreCommand = windows.steps[restore].run.command
  const attachedAt = attach[0].attach_workspace.at
  const restoreSource = {
    'C:\\cortana-ci-source': "$source = 'C:\\cortana-ci-source'",
    'ci-source': "$source = Join-Path $PWD 'ci-source'",
  }[attachedAt]
  assert.ok(restoreSource, 'only the known job-local assembly paths are permitted')
  assert.ok(restoreCommand.includes(restoreSource))
  assert.match(
    restoreCommand,
    /\$receipt\.contract -cne 'cortana\.ci-source\.v1' -or \$receipt\.source_sha -cne \$env:CIRCLE_SHA1/
  )
  assert.match(
    restoreCommand,
    /\$receipt\.restore_sha256 -cnotmatch .*Get-FileHash -LiteralPath \$helper -Algorithm SHA256/
  )
  assert.match(
    restoreCommand,
    /& \$helper -SourceDirectory \$source -Destination .+ -ExpectedSha \$env:CIRCLE_SHA1/
  )
  assert.ok(restoreCommand.indexOf('Get-FileHash') < restoreCommand.indexOf('& $helper'))
  const validateCommand = windows.steps[validate].run.command
  assert.match(validateCommand, /restore-windows-source\.test\.ps1/)
  assert.match(validateCommand, /node scripts\/windows-ci\.mjs/)
})

test('desktop release runs on release tags only, serialized', () => {
  assert.deepEqual(workflow.when, {
    and: [{ not: windowsCandidate }, { not: armCandidate }, releaseTag],
  })
  // CircleCI takes serial-group only on workflow invocations, and one key at most once per
  // workflow, so the whole lane is a job group serialized as a unit.
  assert.deepEqual(workflow.jobs, [
    {
      'desktop-release-lane': {
        'serial-group': '<< pipeline.project.slug >>/desktop-release',
        filters: { tags: { only: '/^v[0-9]+\\.[0-9]+\\.[0-9]+$/' } },
      },
    },
  ])
  assert.doesNotMatch(read('.circleci/config.yml'), /^    serial-group:/m)
  for (const job of lane.jobs) {
    const [name, settings] = Object.entries(job)[0]
    assert.ok(config.jobs[name])
    assert.equal(settings.filters.tags.only, '/^v[0-9]+\\.[0-9]+\\.[0-9]+$/')
  }
  // Jobs that write the feed's shared files run one after another, never side by side.
  assert.deepEqual(entry('desktop-daily-linux').requires, [{ 'desktop-daily-macos': 'terminal' }])
})

test('the tagged MLX producer gets no credentials and hands off only one closed workspace', () => {
  const prep = config.jobs['desktop-prepare-mlx-macos']
  assert.deepEqual(prep.macos, { xcode: '27.2' })
  assert.equal(prep.resource_class, 'm4pro.medium')
  assert.equal(prep.machine, undefined)
  assert.equal(prep.context, undefined)
  assert.equal(entry('desktop-prepare-mlx-macos').context, undefined)
  assert.deepEqual(commands(prep), ['bash scripts/prepare-mlx-release-workspace.sh'])
  assert.deepEqual(prep.steps, [
    'checkout-release-tag',
    {
      run: {
        name: 'Build and verify the locked MLX sidecar without release credentials',
        no_output_timeout: '20m',
        command: 'bash scripts/prepare-mlx-release-workspace.sh',
      },
    },
    {
      persist_to_workspace: {
        root: '/tmp/cortana-mlx-export',
        paths: ['cortana-mlx'],
      },
    },
  ])
  assert.ok(
    !prep.steps.some(
      (step) => typeof step !== 'string' && ('store_artifacts' in step || 'add_ssh_keys' in step)
    )
  )
  assert.deepEqual(entry('desktop-daily-macos').requires, ['desktop-prepare-mlx-macos'])
  assert.deepEqual(config.jobs['desktop-daily-macos'].steps[1], {
    attach_workspace: { at: '/tmp/cortana-mlx-input' },
  })
  assert.match(
    commands(config.jobs['desktop-daily-macos'])[0],
    /^CORTANA_MLX_STAGE_WORKSPACE=\S+ node_modules\//
  )
  assert.ok(
    !commands(config.jobs['desktop-daily-macos']).some((c) =>
      /CORTANA_MLX_PINNED_MACRO_APPROVAL/.test(c)
    )
  )
  assert.ok(entry('desktop-stable').requires.includes('desktop-daily-macos'))
  const producer = read('scripts/prepare-mlx-release-workspace.sh')
  assert.match(producer, /env -i PATH=/)
  assert.match(producer, /tag_git="\$work\/tag-proof[.]git"/)
  assert.match(
    producer,
    /fetch --quiet --no-tags --depth=1 https:\/\/gitlab[.]com\/adea-ai\/ade\/cortana[.]git "refs\/tags\/\$CIRCLE_TAG"/
  )
  assert.match(producer, /FETCH_HEAD\^\{commit\}.*CIRCLE_SHA1/)
  assert.match(producer, /"\$\{clean\[@\]\}" CORTANA_MLX_PINNED_MACRO_APPROVAL=1/)
  assert.doesNotMatch(
    producer,
    /skip.*validation|adea-desktop-release|aws s3|R2_ACCESS|export CORTANA_MLX_PINNED_MACRO_APPROVAL/i
  )
  const stage = read('apps/desktop-electrobun/scripts/stage.ts')
  assert.ok(stage.indexOf('rmSync(sidecarDirectory') < stage.indexOf('  importMlxWorkspace({'))
  assert.match(stage, /if \(importStagedMlx\) \{[\s\S]+?\} else \{[\s\S]+?stage-mlx-runtime[.]mjs/)
})

test('macOS builds on Apple silicon and linux-x64 natively, never emulated', () => {
  const mac = config.jobs['desktop-daily-macos']
  assert.deepEqual(mac.macos, { xcode: '27.2' })
  assert.equal(mac.resource_class, 'm4pro.medium')
  assert.equal(mac.machine, undefined)
  assert.equal(mac.steps[0], 'checkout-release-tag')
  assert.equal(mac.steps[2], 'release-setup')
  const linux = config.jobs['desktop-daily-linux']
  assert.equal(linux.machine, true)
  assert.equal(linux.resource_class, 'adea-ai/linux')
  assert.equal(linux.steps[0], 'checkout-release-tag')
  assert.ok(!linux.steps.includes('runner-setup'))
  assert.match(commands(linux)[0], /Linux x86_64/)
  assert.match(commands(linux)[0], /dpkg-query -s/)
  assert.doesNotMatch(commands(linux)[0], /apt-get|sudo/)
  assert.match(commands(linux)[0], /libwebkit2gtk-4[.]1-0/)
  assert.match(commands(linux)[0], /libayatana-appindicator3-1/)
})

test("releases run the framework's adea-desktop-release for the Electrobun app", () => {
  for (const name of ['desktop-daily-macos', 'desktop-daily-linux', 'desktop-stable'])
    assert.deepEqual(config.jobs[name].environment, {
      DESKTOP_RELEASE_APP_DIR: 'apps/desktop-electrobun',
      ADEA_APP_RENDERER: 'native',
    })
  const steps = config.commands['release-setup'].steps
  const setup = steps.flatMap((step) => (step.run ? [step.run.command ?? step.run] : []))
  // mise and bun's download cache are reused per architecture while what pins them is unchanged.
  assert.deepEqual(config.commands['release-setup'].parameters['cloud-cache'], {
    type: 'boolean',
    default: true,
  })
  const cacheSteps = steps.flatMap((step) =>
    step.when?.condition === '<< parameters.cloud-cache >>' ? step.when.steps : []
  )
  const cacheKeys = cacheSteps.flatMap((step) => (step.save_cache ? [step.save_cache.key] : []))
  assert.equal(cacheSteps.filter((step) => step.restore_cache).length, 2)
  assert.ok(!steps.some((step) => step.save_cache || step.restore_cache))
  assert.deepEqual(cacheKeys, [
    'release-mise-v1-{{ arch }}-v2026.11.5-{{ checksum ".mise.toml" }}',
    'release-bun-v1-{{ arch }}-{{ checksum "bun.lock" }}',
  ])
  assert.ok(setup.some((command) => command.includes('CI_COMMIT_TAG=\\"$CIRCLE_TAG\\"')))
  // Descriptor signing takes only a positive integer run id, never the workflow id (a UUID).
  assert.ok(setup.some((command) => command.includes('CI_PIPELINE_ID=\\"$CIRCLE_BUILD_NUM\\"')))
  assert.ok(!setup.some((command) => command.includes('CIRCLE_WORKFLOW_ID')))
  assert.ok(setup.includes('bun install --frozen-lockfile'))
  const app = JSON.parse(read('apps/desktop-electrobun/package.json'))
  assert.equal(
    app.scripts['release:preflight'],
    'bash ../../scripts/desktop-release-hooks.sh preflight'
  )
  assert.equal(
    app.scripts['release:extend-plan'],
    'bash ../../scripts/desktop-release-hooks.sh extend-plan'
  )
})

test('stable promotion uses the registered Linux runner and the exact release tag', () => {
  const stable = config.jobs['desktop-stable']
  assert.equal(stable.machine, true)
  assert.equal(stable.resource_class, 'adea-ai/linux')
  assert.match(stable.steps[0].run.command, /STABLE_PROMOTION_HELD.*step halt/)
  assert.equal(stable.steps[1], 'checkout-release-tag')
  assert.match(stable.steps[2].run.command, /Linux x86_64/)
  assert.deepEqual(stable.steps[3], { 'release-setup': { 'cloud-cache': false } })
  assert.match(stable.steps[4].run.command, /mktemp -d/)
  assert.match(stable.steps[4].run.command, /trap .*rm -rf.* EXIT/)
  assert.match(
    stable.steps[4].run.command,
    /TMPDIR="\$scratch" node_modules\/.bin\/adea-desktop-release stable/
  )
  assert.ok(!stable.steps.includes('checkout'))
})

test('the dailies get the key contexts, and stable waits for Linux without needing it', () => {
  for (const name of ['desktop-daily-macos', 'desktop-daily-linux']) {
    assert.ok(
      commands(config.jobs[name]).some((command) =>
        command.endsWith('node_modules/.bin/adea-desktop-release daily')
      )
    )
    assert.deepEqual(entry(name).context, [
      'release-feed',
      'cortana-desktop-release',
      'release-please',
    ])
  }
  assert.ok(
    commands(config.jobs['desktop-stable']).some((command) =>
      command.trimEnd().endsWith('node_modules/.bin/adea-desktop-release stable')
    )
  )
  // release-please carries GITLAB_RELEASE_TOKEN, which links the published files on the release.
  assert.deepEqual(entry('desktop-stable').context, ['release-feed', 'release-please'])
  assert.deepEqual(entry('desktop-stable').requires, [
    'desktop-daily-macos',
    { 'desktop-daily-linux': ['success', 'failed', 'canceled'] },
  ])
})

test('the release hooks parse and never trace the add-on key', () => {
  assert.equal(spawnSync('bash', ['-n', path('scripts/desktop-release-hooks.sh')]).status, 0)
  const script = read('scripts/desktop-release-hooks.sh')
  assert.doesNotMatch(script, /set -[a-z]*x|set -o xtrace/)
  assert.match(script, /sign-model-catalog\.mjs/)
  assert.match(script, /model-catalog-v1\.json/)
  // The key is decoded only into the environment of each signing process.
  const uses = script.split('\n').filter((line) => /\$[A-Z_]+_KEY_B64"/.test(line))
  assert.equal(uses.length, 4)
  for (const line of uses) assert.match(line, /^\s*[A-Z_]+="\$\(b64d "\$[A-Z_]+_KEY_B64"\)" /)
})

test('release runs on main only; Windows acceptance runs on release tags or on demand', () => {
  assert.deepEqual(Object.keys(config.workflows).toSorted(), [
    'desktop-release',
    'headless-release',
    'linux-arm64-candidate',
    'release',
    'windows-acceptance',
    'windows-exe-candidate',
  ])
  assert.deepEqual(config.workflows.release.when, {
    and: [
      { not: windowsCandidate },
      { not: firstWindowsCandidate },
      { equal: ['main', '<< pipeline.git.branch >>'] },
      { not: armCandidate },
      { not: firstArmCandidate },
      {
        not: {
          equal: [
            "Merge branch 'ci/cortana-pacman-091-gateless-permit' into 'main'",
            commitSubject,
          ],
        },
      },
    ],
  })
  assert.deepEqual(config.parameters.windows_acceptance.default, false)
  assert.deepEqual(config.workflows['windows-acceptance'].when, {
    and: [
      { not: windowsCandidate },
      { not: firstWindowsCandidate },
      { not: armCandidate },
      { not: firstArmCandidate },
      { or: ['<< pipeline.parameters.windows_acceptance >>', releaseTag] },
    ],
  })
  const headless = config.workflows['headless-release']
  assert.deepEqual(headless.when, workflow.when)
  assert.deepEqual(headless.jobs, [
    {
      'headless-image': {
        filters: { tags: { only: entry('desktop-daily-linux').filters.tags.only } },
      },
    },
  ])
  const release = config.jobs.release
  assert.equal(release.machine, true)
  assert.equal(release.resource_class, 'adea-ai/linux')
  assert.deepEqual(release.steps.slice(0, 2), ['checkout-release-main', 'hosted-release-node'])
  assert.deepEqual(config.workflows.release.jobs, [{ release: { context: 'release-please' } }])
  const image = config.jobs['headless-image']
  assert.equal(image.machine, true)
  assert.equal(image.resource_class, 'adea-ai/linux')
  assert.equal(image.steps[0], 'checkout-release-tag')
  assert.ok(!image.steps.includes('runner-setup'))
  const ociBuild = commands(image).join('\n')
  assert.match(ociBuild, /test "\$\(uname -sm\)" = 'Linux x86_64'/)
  assert.match(ociBuild, /docker info --format .*linux\/x86_64/)
  assert.match(ociBuild, /builder="cortana-headless-\$CIRCLE_BUILD_NUM"/)
  assert.match(ociBuild, /BUILDX_CONFIG="\$scratch"/)
  assert.match(ociBuild, /docker buildx rm --force "\$builder"/)
  assert.match(ociBuild, /trap cleanup EXIT/)
  assert.match(ociBuild, /docker buildx build --builder "\$builder" --platform linux\/amd64/)
  assert.doesNotMatch(ociBuild, /--use|--push|docker system prune/)
  assert.match(
    commands(image).join('\n'),
    /--output type=oci,dest=artifacts\/headless\/cortana-linux-amd64\.oci\.tar/
  )
  assert.ok(image.steps.some((step) => step.store_artifacts?.path === 'artifacts/headless'))
})

test('Cortana MR and train jobs disable test suites and retain Desktop static checks', () => {
  const ci = Bun.YAML.parse(read('.gitlab-ci.yml'))
  // The suites run in a fleet qualification run only (SHADOW_EXPECTED_SHA set); every other
  // pipeline stops at the `never` that follows.
  // hardware-linux-x64 stays paused in every pipeline until its runner has an amd64 base image.
  assert.deepEqual(ci['hardware-linux-x64'].rules[0], { when: 'never' })
  for (const name of ['unit', 'rust-test', 'desktop-core-test']) {
    // It waits for no other job, so a failed check elsewhere in the run does not skip it.
    assert.deepEqual(ci[name].rules[0], { if: '$SHADOW_EXPECTED_SHA', needs: [] }, name)
    assert.deepEqual(ci[name].rules[1], { when: 'never' }, name)
    assert.equal(ci[name].artifacts.reports.junit, 'junit-reports/*.xml', name)
  }
  const desktop = ci['desktop-core-static']
  assert.equal(desktop.stage, 'static')
  assert.match(desktop.script.join('\n'), /cargo fmt/)
  assert.match(desktop.script.join('\n'), /cargo clippy/)
  assert.doesNotMatch(desktop.script.join('\n'), /cargo test|bun test|pytest|smoke/)
  assert.ok(ci.include[0].file.includes('templates/security.yml'))
})

test('verification runs on the merge train and pre-train admission performs no checks', () => {
  const ci = Bun.YAML.parse(read('.gitlab-ci.yml'))
  // Besides merge requests, only a fleet qualification run for the exact commit it names.
  assert.deepEqual(ci.workflow.rules, [
    { if: '$SHADOW_EXPECTED_SHA && $CI_COMMIT_SHA != $SHADOW_EXPECTED_SHA', when: 'never' },
    {
      if: '$SHADOW_EXPECTED_SHA && ($CI_PIPELINE_SOURCE == "pipeline" || $CI_PIPELINE_SOURCE == "api")',
      auto_cancel: { on_new_commit: 'none', on_job_failure: 'none' },
    },
    { if: '$CI_PIPELINE_SOURCE == "schedule"' },
    { if: '$CI_PIPELINE_SOURCE == "web"' },
    { if: '$CI_PIPELINE_SOURCE == "api"' },
    // A release tag runs the desktop release lane and no template job.
    { if: '$CI_COMMIT_TAG', auto_cancel: { on_new_commit: 'none', on_job_failure: 'none' } },
    {
      if: '$CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH',
      auto_cancel: { on_new_commit: 'none', on_job_failure: 'none' },
    },
    { if: '$CI_PIPELINE_SOURCE == "merge_request_event"' },
    { when: 'never' },
  ])
  // The template revision is pinned by commit, and every job that sets its own script or
  // before_script starts with the qualification guard.
  assert.match(ci.include[0].ref, /^[0-9a-f]{40}$/)
  const guard = ['.adea-qualification-guard', 'script']
  for (const name of ['mr-admission', 'release-consistency-guard'])
    assert.deepEqual(ci[name].script[0], guard, name)
  for (const name of ['desktop-core-static', 'desktop-core-test', 'hardware-linux-x64'])
    assert.deepEqual(ci[name].before_script[0], guard, name)
  const onlyTrain =
    '$CI_PIPELINE_SOURCE == "merge_request_event" && $CI_MERGE_REQUEST_EVENT_TYPE != "merge_train"'
  for (const name of [
    'static',
    'build',
    'rust-format',
    'rust-lint',
    'python-lint',
    'desktop-core-static',
  ])
    assert.deepEqual(ci[name].rules[0], { if: onlyTrain, when: 'never' }, name)
  for (const name of [
    'static',
    'build',
    'rust-format',
    'rust-lint',
    'python-lint',
    'desktop-core-static',
  ])
    assert.deepEqual(ci[name].rules[1], ['.adea-rules', 'not-draft'], name)
  const train =
    '$CI_PIPELINE_SOURCE == "merge_request_event" && $CI_MERGE_REQUEST_EVENT_TYPE == "merge_train"'
  for (const name of ['secret-scan', 'semgrep', 'dependency-audit', 'commit-identity'])
    assert.ok(
      ci[name].rules.some((rule) => rule.if === train),
      name
    )
  for (const name of ['secret-scan', 'semgrep', 'dependency-audit', 'commit-identity'])
    assert.deepEqual(ci[name].rules[0], ['.adea-rules', 'not-draft'], name)
  assert.deepEqual(ci['release-mr'].rules, [{ when: 'never' }])
  assert.match(ci['release-consistency-guard'].rules.at(-1).if, /merge_train/)
  const admission = ci['mr-admission']
  assert.equal(admission.variables.GIT_STRATEGY, 'none')
  assert.deepEqual(admission.before_script, [])
  assert.deepEqual(admission.after_script, [])
  // The qualification guard, then the one line the job prints.
  assert.equal(admission.script.length, 2)
  assert.match(admission.script[1], /^echo .*no code verification was performed/)
  assert.equal(admission.rules.filter((rule) => rule.if?.includes('merge_train')).length, 0)
})
