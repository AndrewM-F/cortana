# Windows x64 release and install check

## Release lane

A release tag runs `desktop-daily-windows` (`.gitlab-ci.yml`) on the CI-only Windows build host, the
self-hosted shell runner tagged `adea-windows` (windows11). Hosted GitLab runners are off for the
group. The job only calls `scripts/desktop-release-windows.ps1`, which sets up the pinned tools,
installs the locked workspace and runs the App Framework's `ci/desktop-release.sh daily` under Git
Bash with `ADEA_APP_RENDERER=cef`. It publishes into the tag's release on
`https://adea.dev/releases/cortana/<tag>/`:

- `Cortana-<tag>-windows-x64-Setup.zip`: the Electrobun installer (`Cortana-Setup.exe` plus its
  `.installer` payload)
- `Cortana-<tag>-windows-x64.tar.zst`: the update archive
- `daily-windows-x64.json`: the signed update descriptor
- `archive-receipt-windows-x64.json`: tag, source commit, renderer (`cef`), `signed: false`, runner and
  job, build times, and the name, size and SHA-256 of each file above. A copy is kept as the job's
  artifact (`desktop-release-receipts/`).

The package is **unsigned** (no Authenticode certificate yet, #320). Windows SmartScreen will warn on
first run. Do not describe it as a trusted or Stable-quality download.

## Install / upgrade / uninstall check

`scripts/windows-install-check.ps1` checks a Setup ZIP on a Windows machine without clicking anything.
Run it from an interactive desktop session (an SSH or service session has no window station for the
renderer), for example through a scheduled task in the logged-in session:

```powershell
$check = 'scripts\windows-install-check.ps1'
& $check -Step all -SetupZip .\Cortana-v0.92.2-windows-x64-Setup.zip -ExpectVersion 0.92.2 `
  -UpgradeZip .\Cortana-v0.92.3-windows-x64-Setup.zip -UpgradeVersion 0.92.3 -Evidence .\check.jsonl
```

Steps (each also runs alone with `-Step <name>`; each appends one JSON line to `-Evidence`):

| Step          | What it checks                                                                                                                                                                                                                                                                                                                                                                                                         |
| ------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `install`     | Runs the ZIP's installer with `ELECTROBUN_INSTALLER_UI_AUTOCLOSE=1`; exit 0; the app is under `%LOCALAPPDATA%\ai.cortana.desktop.electrobun`; `launcher.exe`, the `cortana-desktop-bridge.exe` and `cortana.exe` sidecars and the CEF runtime (`libcef.dll`, `icudtl.dat`, `v8_context_snapshot.bin`, `chrome_elf.dll`) are present; the installed `version.json` matches; records the installer's Authenticode status |
| `launch`      | Starts the installed launcher with `CORTANA_DESKTOP_SMOKE=1`; the bridge must answer `desktop_info` with the expected version. `-SeedData` writes a marker into the app's data directory                                                                                                                                                                                                                               |
| `upgrade`     | Runs the newer Setup ZIP over the installed app; checks the tree and the new version                                                                                                                                                                                                                                                                                                                                   |
| `verify-data` | The marker written before the upgrade is still there                                                                                                                                                                                                                                                                                                                                                                   |
| `uninstall`   | Runs the registered quiet uninstaller, waits for its detached cleanup, records anything it left, then removes leftovers (install folder, shortcuts, uninstall key); no Cortana process may remain                                                                                                                                                                                                                      |

Windows 11 is covered on windows11. Windows 10 needs a separate machine and is run by hand.

User data (`%LOCALAPPDATA%\ai.cortana.desktop.electrobun\stable`) survives an upgrade; the uninstaller removes it with the app.
