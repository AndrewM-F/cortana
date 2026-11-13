# Cortana Desktop core

`core` holds the shell-independent Rust desktop logic and the `cortana-desktop-bridge` binary that the
[Electrobun shell](../desktop-electrobun/) runs as a sidecar. It is its own Cargo workspace.

```sh
bun run desktop:core:test
bun run desktop:core:clippy
```

Download, first launch, development and CI: [Cortana development](https://adea.dev/docs/reference/cortana/development/).
