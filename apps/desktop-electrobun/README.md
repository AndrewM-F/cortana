# Cortana Desktop (Electrobun shell)

This is the Electrobun shell that will replace the Tauri shell in `apps/desktop`. It is
built on [`@adea-ai/app-framework`](https://github.com/adea-ai/app-framework) and
uses the system webview (renderer `native`, no CEF). Until it covers every command, the
Tauri app stays the shipped desktop app, and this shell gains one command group at a time.

```
apps/web                    the one UI (Solid); invokeDesktop() picks the shell transport
apps/desktop/core           shell-independent Rust desktop logic + the cortana-desktop-bridge binary
apps/desktop/src-tauri      the Tauri shell; its commands wrap apps/desktop/core
apps/desktop-electrobun     this shell: Bun host (framework desktop-host + service registry)
```

## How a command reaches Rust

1. The renderer calls `invokeDesktop(command, args)` (`apps/web/src/api.ts`).
   `apps/web/src/desktopTransport.ts` sends it to Tauri IPC in the Tauri shell, or to the
   framework service of the same name in this shell, through the framework desktop
   client's authenticated loopback channel.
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
   jobs) run it from Rust, exactly as the Tauri shell does. The runtime ships beside the
   bridge at `Resources/app/sidecars/cortana` (`.exe` on Windows) as a plain executable, not
   a second sidecar service; the host passes its path to the bridge with `--cortana-cli`.
   The connector workspace the installer builds the connector environment from ships at
   `Resources/app/cortana-connectors` and reaches the bridge with `--connector-workspace`.

A Rust error reaches the renderer as a framework `service_error` carrying the bridge's
message, so the Electrobun shell shows the same readable errors as the Tauri shell.

Native dialogs stay on the host. `src/bun/desktop-pickers.ts` serves the commands that start
with a dialog (`desktop_path_pick`, `desktop_settings_import`, `desktop_database_restore` and
`desktop_vault_export_start`) with the framework's folder and open-file dialogs, then passes
the picked path to the bridge commands in `PICKER_BRIDGE_COMMANDS`, which the renderer cannot
call. Electrobun 2.0.5 has no save dialog, so the picker kinds that choose where to write a
file, and `desktop_database_backup`, report that they are not available yet.

`BRIDGE_COMMANDS` in `src/bun/desktop-services.ts` lists the commands this shell serves;
the bridge runs them concurrently. Any other command fails with "is not available in this
Cortana Desktop build yet". To migrate a group, move its logic into `apps/desktop/core` and
leave the Tauri command as a thin wrapper. Then add the command names to `COMMANDS` in `bridge.rs` and to `BRIDGE_COMMANDS`
in `src/bun/desktop-services.ts`. A test checks that the two lists stay in step.

## Identity and data

The identifier is `ai.cortana.desktop.electrobun`, not the Tauri app's
`ai.cortana.desktop`. Each shell therefore keeps its own app data (webview storage and the
saved loopback port), and both can be installed during the transition. Both shells read
and write the same Cortana configuration (`~/.config/cortana/config.toml`, or
`CORTANA_CONFIG`) and the same secure-storage entries, because those belong to the user's
Cortana install rather than to a shell. The app name is also `Cortana`, so rename one of
the bundles before installing both side by side on macOS. The version follows
`apps/web/package.json`, which Release Please bumps.

Start at login registers the Electrobun launcher under its own entry name (the app slug),
so it never replaces the Tauri shell's entry.

## Build and run

From the repository root (Rust toolchain and Bun 1.4 required):

```sh
bun run desktop:electrobun:stage   # cargo-build the bridge and runtime, stage build/client + build/sidecars
bun run desktop:electrobun:build   # web build + stage + Electrobun dev build
bun run desktop:electrobun:dev     # web build + stage + `electrobun dev`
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
