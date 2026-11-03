import { join } from 'node:path'
import { createMacosDmg } from '@adea-ai/app-framework/macos-dmg'
import { appConfig } from '../src/app-config'
import { macosSigningEnv } from './macos-signing'

const [environment, ...extra] = process.argv.slice(2)
if (!environment || !['dev', 'stable'].includes(environment) || extra.length)
  throw new Error('Expected dev or stable build environment')
const env = { ...macosSigningEnv(process.env, process.platform, environment) }
if (process.platform === 'win32') {
  const tar = Bun.spawnSync({ cmd: ['tar', '--version'], stdout: 'pipe', stderr: 'pipe', env })
  if (tar.exitCode !== 0) throw new Error('A working tar executable is required')
  if (/GNU tar/i.test(tar.stdout.toString())) env.TAR_OPTIONS = '--force-local'
}
const child = Bun.spawn({
  cmd: [
    'node',
    join('node_modules', 'electrobun', 'bin', 'electrobun.cjs'),
    'build',
    `--env=${environment}`,
  ],
  env,
  stdin: 'inherit',
  stdout: 'inherit',
  stderr: 'inherit',
})
if ((await child.exited) !== 0) throw new Error('Desktop build failed')
if (environment === 'stable' && process.platform === 'darwin') {
  const bundle = appConfig.name.replaceAll(' ', '')
  createMacosDmg({
    appName: appConfig.name,
    appPath: join('build', `stable-macos-${process.arch}`, `${appConfig.name}.app`),
    outputPath: join('artifacts', `macos-${process.arch}-${bundle}.dmg`),
  })
}
