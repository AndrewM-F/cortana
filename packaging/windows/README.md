# Windows x64 release and install check

## Release lanes

Releases are built on GitHub. `.github/workflows/desktop-release.yml` builds the Windows x64 package on a
hosted `windows-2025` runner, and `scripts/release/hosted-preview-smoke.ts` runs the install check below on
it with `-HostedNativePreview`. GitLab verifies the build and publishes it to the
[GitHub release](https://github.com/AndrewM-F/cortana/releases).

The GitLab lane is off while `DESKTOP_GITHUB_UNSIGNED_PREVIEW` is `1`, which tag pipelines require. In that lane
`desktop-daily-windows` (`.gitlab-ci.yml`) runs on the CI-only Windows build host, the
self-hosted shell runner tagged `adea-windows` (windows11). Hosted GitLab runners are off for the
group. The job only calls `scripts/desktop/desktop-release-windows.ps1`, which sets up the pinned tools,
installs the locked workspace and runs the App Framework's `ci/desktop-release.sh daily` under Git
Bash with `ADEA_APP_RENDERER=cef`. It publishes into the tag's release on
`https://adea.dev/releases/cortana/<tag>/`:

- `Cortana-<tag>-windows-x64-Setup.exe`: the standalone installer, one file to download and run. The
  framework's lane (App Framework releases with `adea-release stage-windows-standalone`) builds it
  after the descriptors are signed, from the Setup ZIP's `Cortana-Setup.exe`, its metadata and the
  update archive, with a pinned Zig. It unpacks those into a private `%TEMP%` folder, runs the same
  Setup and removes the folder. It is requested by listing it in `dailyRequiredDownloadAssets`
  (`apps/desktop-electrobun/release-config.json`); no update descriptor names it.
- `Cortana-<tag>-windows-x64-Setup.zip`: the Electrobun installer (`Cortana-Setup.exe` plus its
  `.installer` payload)
- `Cortana-<tag>-windows-x64.tar.zst`: the update archive
- `daily-windows-x64.json`: the signed update descriptor
- `archive-receipt-windows-x64.json`: tag, source commit, renderer (`cef`), `signed: false`, runner and
  job, build times, and the name, size and SHA-256 of each file above, the Setup EXE included. A copy is kept as the job's
  artifact (`desktop-release-receipts/`).

The package is **unsigned** (no Authenticode certificate yet, #320). Windows SmartScreen will warn on
first run. Do not describe it as a trusted or Stable-quality download.

## Install / upgrade / uninstall check

`scripts/desktop/windows-install-check.ps1` checks either installer, the standalone Setup EXE or the Setup ZIP,
on a Windows machine without clicking anything.
Run it from an interactive desktop session (an SSH or service session has no window station for the
renderer), for example through a scheduled task in the logged-in session:

```powershell
$check = 'scripts\desktop\windows-install-check.ps1'
& $check -Step all -Installer .\Cortana-v0.92.2-windows-x64-Setup.exe -ExpectVersion 0.92.2 `
  -UpgradeInstaller .\Cortana-v0.92.3-windows-x64-Setup.exe -UpgradeVersion 0.92.3 -Evidence .\check.jsonl
```

`-Installer` and `-UpgradeInstaller` take a `Setup.exe` or a `Setup.zip` (`-SetupZip` and `-UpgradeZip`
are their older names). Without `-UpgradeInstaller`, `all` runs install, launch and uninstall.

Steps (each also runs alone with `-Step <name>`; each appends one JSON line to `-Evidence`):

| Step          | What it checks                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `install`     | Runs the standalone EXE, or the ZIP's installer, with `ELECTROBUN_INSTALLER_UI_AUTOCLOSE=1`; exit 0; the EXE left no `%TEMP%\af-*` folder; the app is under `%LOCALAPPDATA%\ai.cortana.desktop.electrobun`; `launcher.exe`, the `cortana-desktop-bridge.exe` and `cortana.exe` sidecars and the CEF runtime (`libcef.dll`, `icudtl.dat`, `v8_context_snapshot.bin`, `chrome_elf.dll`) are present; the installed `version.json` matches; records the installer's Authenticode status                                                                                                                                                                                                                          |
| `launch`      | Starts the installed launcher with `CORTANA_DESKTOP_SMOKE=1`; the bridge must answer `desktop_info` with the expected version. `-SeedData` writes a marker into the app's data directory                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `upgrade`     | Runs the newer installer over the installed app; checks the tree and the new version                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `verify-data` | The marker written before the upgrade is still there                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `uninstall`   | Runs the registered uninstall command exactly as Windows does: `QuietUninstallString`, or with `-Via UninstallString` the command Settings > Apps > Uninstall runs (with `ELECTROBUN_INSTALLER_UI_AUTOCLOSE=1`). Both must be `uninstall.exe --uninstall --quiet --delete-data`. After the detached cleanup nothing may remain under `%LOCALAPPDATA%\ai.cortana.desktop.electrobun`, nor the uninstall key, a Cortana shortcut or a Cortana process. Markers planted beside the install root (`%LOCALAPPDATA%\ai.cortana.desktop.electrobun-uninstall-check`, and a `canary` channel directory) must survive. `-AllowDataKept` checks an older build that keeps the data. The check then removes what is left |

Windows 11 is covered on windows11. Windows 10 needs a separate machine and is run by hand.

User data (`%LOCALAPPDATA%\ai.cortana.desktop.electrobun\stable`, for example `CEF`, `updates-v2` and
`desktop-origin-port`) survives an upgrade. Uninstalling removes it with the app: the installer
registers both `UninstallString` and `QuietUninstallString` as
`uninstall.exe --uninstall --quiet --delete-data` (the app-framework's `uninstall.deleteUserData`,
set in `apps/desktop-electrobun/src/app-config.ts`), so Settings > Apps > Uninstall and a quiet
uninstall leave nothing under `%LOCALAPPDATA%\ai.cortana.desktop.electrobun`. Settings asks for
confirmation before it runs the command. The uninstaller deletes only its own channel root: the
desktop app's data. Cortana's own configuration and knowledge base (`%USERPROFILE%\.config\cortana`
and `%USERPROFILE%\.local\share\cortana`, or `XDG_CONFIG_HOME` / `XDG_DATA_HOME`) belong to the
user's Cortana install, which the CLI shares, so uninstalling the desktop app keeps them. An install
from an older build registers the keep-data commands until its next update, which registers the new
ones.
