#!/usr/bin/env bash
# One-shot environment setup for a fresh checkout or git worktree.
# Installs JS/Python/Rust dependencies, retains worktree-local build outputs, and
# reports optional local tooling (sccache, cargo-nextest).
set -euo pipefail

cd "$(dirname "$0")/../.."

# The old setup linked both Cargo target directories into a shared cache. A
# later build in another checkout can replace an executable after Cargo's lock
# is released. Preserve existing links and stop before doing work so they can be
# removed deliberately without deleting the shared cache or its contents.
for target in target apps/desktop/core/target; do
  if [ -L "$target" ]; then
    echo "error: $target is a symlink; Cargo outputs must be local to this worktree." >&2
    echo "Remove that symlink after checking its destination; the target directory will not be deleted." >&2
    exit 1
  fi
done

echo "==> bun install"
bun install --frozen-lockfile

echo "==> uv sync (python dev env)"
uv sync --frozen

echo "==> cargo fetch"
cargo fetch --locked

# sccache only caches non-incremental compiles (dev profile keeps incremental
# on for fast local iteration), so its payoff here is release/desktop builds.
if command -v sccache >/dev/null 2>&1; then
  echo "==> sccache detected: $(sccache --version)"
  if ! grep -q 'rustc-wrapper' "${CARGO_HOME:-$HOME/.cargo}/config.toml" 2>/dev/null; then
    cat <<'EOF'
    sccache is installed but not enabled. Add to ~/.cargo/config.toml to share
    release-mode artifacts across worktrees:

      [build]
      rustc-wrapper = "sccache"

EOF
  else
    echo "    rustc-wrapper already configured"
  fi
else
  echo "    sccache not installed (brew install sccache)"
fi

if command -v cargo-nextest >/dev/null 2>&1; then
  echo "==> cargo-nextest detected: $(cargo-nextest --version | head -1)"
  echo "    use 'cargo nextest run' for parallel Rust tests"
else
  echo "    cargo-nextest not installed (brew install cargo-nextest)"
fi

echo "==> done"
