# Cortana Desktop (Electrobun shell)

This is the Cortana Desktop shell. It is built on
[`@adea-ai/app-framework`](https://github.com/adea-ai/app-framework) and uses the system webview
(renderer `native`, no CEF).

```
apps/web                    the one UI (Solid); invokeDesktop() picks the shell transport
apps/desktop/core           Rust desktop logic + the cortana-desktop-bridge binary (own Cargo workspace)
apps/desktop-electrobun     this shell: Bun host (framework desktop-host + service registry)
```

## How a command reaches Rust

1. The renderer calls `invokeDesktop(command, args)` (`apps/web/src/api/api.ts`).
   `apps/web/src/api/desktopTransport.ts` sends it to the framework service of the same name,
   through the framework desktop client's authenticated loopback channel.
2. `src/bun/desktop-services.ts` registers each migrated command with the framework's
   `registerSidecarServices`, which forwards the call to the bridge.
3. `src/bun/bridge.ts` runs `cortana-desktop-bridge` with the framework sidecar host
   (`@adea-ai/app-framework/sidecar`): it starts the bridge with the host, respawns it on
   the next request after a crash (at most 3 times a minute), and kills it when the window
   closes or the host exits. The bridge also exits when its stdin closes.
4. The bridge (`apps/desktop/core/src/bridge.rs`) speaks the framework sidecar protocol:
   one `{id, command, args}` JSON line per request and one `{id, ok, value | error}` line
   per reply. Requests are capped at 1 MiB, the same limit the host services accept, and
   replies at 8 MiB.
5. Commands that need the bundled `cortana` runtime (services, backups, exports, source
   jobs) run it from Rust. The runtime ships beside the
   bridge at `Resources/app/sidecars/cortana` (`.exe` on Windows) as a plain executable, not
   a second sidecar service; the host passes its path to the bridge with `--cortana-cli`.
   The connector workspace the installer builds the connector environment from ships at
   `Resources/app/cortana-connectors` and reaches the bridge with `--connector-workspace`.

A Rust error reaches the renderer as a framework `service_error` carrying the bridge's
message, so the renderer shows the bridge's readable error.

Native dialogs stay on the host. `src/bun/desktop-pickers.ts` serves the commands that start
with a dialog (`desktop_path_pick`, `desktop_settings_import`, `desktop_settings_export`,
`desktop_database_backup`, `desktop_database_restore` and `desktop_vault_export_start`) with the
framework's folder and open-file dialogs, then passes the picked path to the bridge commands in
`PICKER_BRIDGE_COMMANDS`, which the renderer cannot call. Electrobun 2.0.5 has no save dialog,
and neither shell uses one: for a kind that chooses where to write a file the user picks a
folder and core (`apps/desktop/core/src/save_targets.rs`) names a new file in it, such as
`cortana-settings-2026-10-29.json` (UTC date) or `cortana-github-token.json`, adding `-2`,
`-3`, ... rather than replacing an existing file. The written path comes back to the UI.

At startup the host asks the bridge to reconcile the connector environment
(`desktop_connector_reconcile`, in `STARTUP_BRIDGE_COMMANDS`); core repairs a previously
configured environment that has drifted from the bundled connector workspace, and leaves a
first run to System readiness.

## Updates

`src/bun/index.ts` serves the six `desktop_update_*` commands from the framework desktop
updater (`@adea-ai/app-framework/desktop-updater`), with the command names, arguments and
snapshot shape the renderer expects:

- the channel (`stable`, `pre-release` or `dev`) persists in `update-channel.json` in the app
  data directory and is read again for every check; `pre-release` follows the daily feed;
- a check discovers the channel's signed descriptor for this platform
  (`<stable|daily|dev>-<platform>.json` in release-config.json) on GitHub releases and accepts it
  only when it is signed by a key in `releaseSigningKeys` and newer than the running version;
- install downloads and verifies the archive, extracts it beside the install (the framework
  staged swap, which requires both sidecars), and with `restart` arms the framework update
  helper (`Resources/app/update-helper.js`, staged by `scripts/stage.ts`) and quits; the helper
  swaps the tree in and relaunches, and `resumeUpdate` cleans up on the next start;
- cancel stops a download in flight; staging and a staged update finish.

On a platform Cortana does not release, the commands report `unavailable`.

## Release lane

`release-config.json` is the framework release configuration: macOS arm64, Windows x64 and
Linux x64 installers and update archives named `Cortana-<tag>-<platform>...`, dev, daily and
stable descriptors per platform, the version from `apps/web/package.json` on Release Please
tags, and both sidecars (`cortana-desktop-bridge`, `cortana`), which installer qualification and
update staging require. The `release:*` scripts are the ones the framework's reusable release
workflows call.

Pull requests build and smoke-launch the dev shell on each OS. The release payload is built,
staged, inspected and installer-qualified on all three OSes by the release lane, which cuts a dev
release on every push to main.

Publishing runs on the framework's reusable `desktop-release-control.yml`,
`desktop-release-assets.yml` and `desktop-release-finalize.yml`, called from the workflows of the
same names in `.github/workflows/` and pinned to a full framework commit SHA. `releaseWorkflows`
names the control and assets callers, the only runs the framework CLIs accept as release
provenance. There are no dev releases. The daily schedule cuts a daily and then promotes
a qualified daily to stable, and finalize publishes the Release Please draft after a successful
daily assets run; [docs/release-policy.md](../../docs/release-policy.md) has the details. The
assets caller passes the update-signing key from the `DESKTOP_UPDATE_SIGNING_KEY` secret as the
framework's `ADEA_RELEASE_SIGNING_KEY` with key id `cortana-desktop-2026b`, whose public key is in
`releaseSigningKeys`.

`BRIDGE_COMMANDS` in `src/bun/desktop-services.ts` lists the commands this shell serves;
the bridge runs them concurrently. Any other command fails with "is not available in this
Cortana Desktop build yet". To add a command, implement it in `apps/desktop/core`, then add its
name to `COMMANDS` in `bridge.rs` and to `BRIDGE_COMMANDS` in `src/bun/desktop-services.ts`. A
test checks that the two lists stay in step.

## Identity and data

The identifier is `ai.cortana.desktop.electrobun`; the shell keeps its app data (webview storage
and the saved loopback port) under it. The Cortana configuration (`~/.config/cortana/config.toml`,
or `CORTANA_CONFIG`) and the secure-storage entries belong to the user's Cortana install rather
than to the shell. The version follows `apps/web/package.json`, which Release Please bumps.

Start at login registers the launcher under the app slug.

## Build and run

From the repository root (Rust toolchain and Bun 1.4 required):

```sh
bun run desktop:electrobun:stage   # cargo-build the bridge and runtime, stage build/client + build/sidecars
bun run desktop:electrobun:build   # web build + stage + Electrobun dev build
bun run desktop:electrobun:dev     # web build + stage + `electrobun dev`
bun run desktop:developer-app      # Cortana (Dev): the shell from this checkout, UI hot-reloading from Vite
bun run desktop:developer-app:install  # add the Cortana (Dev) launcher to /Applications
bun run desktop:electrobun:test    # host tests (uses the cargo-built bridge when present)
bun run desktop:electrobun:smoke   # launch the dev build; pass when the bridge answers desktop_info
```

The smoke script starts the built launcher with `CORTANA_DESKTOP_SMOKE=1` and isolated user
directories. The host then asks the bridge for `desktop_info`, prints a
`CORTANA_DESKTOP_SMOKE_RESULT=pass {...}` line and exits. The script kills the process tree
when the app exits or after its timeout. On Linux, run it under
`xvfb-run -a dbus-run-session --`. CI runs the build and this smoke test on macOS, Windows and
Linux (the `Electrobun / Desktop` check in `.github/workflows/desktop.yml`).

`stage` expects `apps/web/dist`. The build and dev scripts build it first. The bridge
ships at `Resources/app/sidecars/cortana-desktop-bridge` and the runtime at
`Resources/app/sidecars/cortana` (`.exe` on Windows). Set `CORTANA_DESKTOP_BRIDGE` or
`CORTANA_DESKTOP_CLI` to run the host against binaries outside the bundle.
