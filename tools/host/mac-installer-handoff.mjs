import { copyFile, mkdir, realpath, writeFile } from 'node:fs/promises'
import { delimiter, join } from 'node:path'
import { Effect } from 'effect'
import { hostNative, runHostOperation } from './operation-effect.mjs'

export const macInstallerOpenScript = `#!/bin/sh
set -eu
[ "$#" -eq 2 ] && [ "$1" = "-n" ] && [ "$2" = "$CORTANA_SMOKE_INSTALLER_BUNDLE" ] || exit 64
unset ELECTROBUN_INSTALLER_UI_AUTOCLOSE
cd "$2/Contents/MacOS"
[ -f launcher ] && [ ! -L launcher ] && [ -x launcher ] || exit 65
if /usr/bin/cmp -s "$CORTANA_SMOKE_ORIGINAL_EXTRACTOR" launcher; then exit 66; fi
code=0
./launcher || code=$?
printf '%s\\n' "$code" > "$CORTANA_SMOKE_INSTALLER_EXIT"
exit "$code"
`

/** @param {string} home @param {string} bundle */
export function hostedMacInstallerHandoffEffect(home, bundle) {
  return Effect.gen(function* () {
    const bin = join(home, 'hosted-installer-bin')
    yield* hostNative(() => mkdir(bin, { mode: 0o700 }))
    const exitFile = join(home, 'installed-launch-exit')
    const extractor = join(home, 'original-extractor')
    yield* hostNative(() => copyFile(join(bundle, 'Contents', 'MacOS', 'launcher'), extractor))
    const open = join(bin, 'open')
    yield* hostNative(() => writeFile(open, macInstallerOpenScript, { mode: 0o700, flag: 'wx' }))
    return {
      open,
      exitFile,
      env: {
        PATH: [bin, process.env.PATH ?? '/usr/bin:/bin'].join(delimiter),
        ELECTROBUN_INSTALLER_UI_AUTOCLOSE: '1',
        CORTANA_SMOKE_INSTALLER_BUNDLE: bundle,
        CORTANA_SMOKE_ORIGINAL_EXTRACTOR: extractor,
        CORTANA_SMOKE_INSTALLER_EXIT: exitFile,
      },
    }
  })
}

/** @param {string} path @param {AbortSignal} [signal] */
export function resolveHostedMacBundle(path, signal) {
  return runHostOperation(
    hostNative(() => realpath(path)),
    { signal }
  )
}
