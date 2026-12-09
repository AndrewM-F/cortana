#!/usr/bin/env bash
set -euo pipefail

# Run the real setup script in two disposable checkout roots, then build a tiny
# Rust crate in each resulting local target directory. Dependency setup commands
# are stubbed; Cargo builds and artifact assertions use the real Rust toolchain.
ROOT="$(mktemp -d "${TMPDIR:-/tmp}/cortana-cargo-worktrees.XXXXXX")"
trap 'rm -rf "$ROOT"' EXIT

unset CARGO_TARGET_DIR
SCRIPT_SOURCE="$(cd "$(dirname "$0")" && pwd)/setup-worktree.sh"
STUB_BIN="$ROOT/stubs"
mkdir -p "$STUB_BIN"
for command in bun uv cargo; do
  cat >"$STUB_BIN/$command" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "$1" == fetch ]]; then
  exit 0
fi
if [[ "$1" == install || "$1" == sync ]]; then
  exit 0
fi
printf 'unexpected stub command: %s\n' "$*" >&2
exit 1
EOF
  chmod +x "$STUB_BIN/$command"
done

make_checkout() {
  local checkout="$1" marker="$2"
  mkdir -p "$checkout/src" "$checkout/scripts/ops"
  cp "$SCRIPT_SOURCE" "$checkout/scripts/ops/setup-worktree.sh"
  cat >"$checkout/Cargo.toml" <<'EOF'
[package]
name = "worktree-target-check"
version = "0.1.0"
edition = "2021"
EOF
  cat >"$checkout/src/main.rs" <<EOF
fn main() { println!("$marker"); }
EOF
}

make_checkout "$ROOT/checkout-one" one
make_checkout "$ROOT/checkout-two" two

for checkout in "$ROOT/checkout-one" "$ROOT/checkout-two"; do
  HOME="$ROOT/home" CORTANA_BUILD_CACHE="$ROOT/shared-cache" \
    PATH="$STUB_BIN:$PATH" bash "$checkout/scripts/ops/setup-worktree.sh"
done

cargo generate-lockfile --manifest-path "$ROOT/checkout-one/Cargo.toml"
cargo generate-lockfile --manifest-path "$ROOT/checkout-two/Cargo.toml"
cargo build --manifest-path "$ROOT/checkout-one/Cargo.toml" --target-dir "$ROOT/checkout-one/target" --locked
cargo build --manifest-path "$ROOT/checkout-two/Cargo.toml" --target-dir "$ROOT/checkout-two/target" --locked

one_target="$ROOT/checkout-one/target"
two_target="$ROOT/checkout-two/target"
one_binary="$one_target/debug/worktree-target-check"
two_binary="$two_target/debug/worktree-target-check"

test -d "$one_target"
test -d "$two_target"
test ! -L "$one_target"
test ! -L "$two_target"
test ! "$one_target" -ef "$two_target"
test ! -e "$ROOT/shared-cache"
test -x "$one_binary"
test -x "$two_binary"
test "$("$one_binary")" = one
test "$("$two_binary")" = two
printf 'Cargo outputs are isolated: %s and %s\n' "$one_binary" "$two_binary"
