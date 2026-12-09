#!/usr/bin/env bash
# Provides Debian/Ubuntu packages without root, for CI hosts with no passwordless sudo (the
# self-hosted Linux Docker runners). A release job calls it with the packages that are not installed
# when `sudo -n` fails, or when the job container runs as an unprivileged user (always, in the
# ci-desktop image).
#
# Copied verbatim from adea-ai/ade/adea: it is the same mechanism on the same runners. Move it to a
# shared home when a third repository needs it.
#
#   bash scripts/desktop/linux-user-packages.sh jq libasound2-dev libnss3 ...
#
# - jq: the pinned static jq release binary, checked against its SHA-256, in ~/.cache/adea-jq/<ver>.
# - Everything else: `apt-get download` of the packages and every dependency the host lacks (the
#   versions apt resolves from the host's signed indexes), each .deb checked against the SHA256 of
#   its Packages entry, then `dpkg-deb -x` into ~/.cache/adea-debs/<codename>/<key>, where <key>
#   hashes the exact package=version set. Nothing runs maintainer scripts or writes outside ~/.cache.
#   A -dev package also brings its pkg-config sibling (libnss3 -> libnss3-dev) so the build can
#   `pkg-config nss`.
# - Each cache directory is built under mktemp and published with one rename, so concurrent jobs on
#   the same host never see a half-extracted tree; the loser of a race discards its copy.
# - PATH, PKG_CONFIG_PATH, CPATH, LIBRARY_PATH and LD_LIBRARY_PATH are appended to $BASH_ENV.
set -euo pipefail

JQ_VERSION=1.8.1
# sha256sum.txt of the jq-1.8.1 GitHub release (jqlang/jq), jq-linux-amd64.
JQ_SHA256=020468de7539ce70ef1bceaf7cde2e8c4f2ca6c3afb84642aabc5c97d9fc2a0d

: "${BASH_ENV:?BASH_ENV must name the file later steps source}"
cache="${XDG_CACHE_HOME:-$HOME/.cache}"
mkdir -p "$cache"

want=()
for pkg in "$@"; do
  case "$pkg" in
    jq) command -v jq >/dev/null || want_jq=1 ;;
    *) dpkg -s "$pkg" >/dev/null 2>&1 || want+=("$pkg") ;;
  esac
done

if [ "${want_jq:-}" = 1 ]; then
  [ "$(uname -m)" = x86_64 ] || { echo "no pinned jq for $(uname -m)" >&2; exit 1; }
  jq_dir="$cache/adea-jq/$JQ_VERSION"
  if [ ! -x "$jq_dir/bin/jq" ]; then
    mkdir -p "$cache/adea-jq"
    jq_tmp="$(mktemp -d "$cache/adea-jq/.build.XXXXXX")"
    mkdir -p "$jq_tmp/bin"
    curl -fsSL --retry 3 -o "$jq_tmp/bin/jq" \
      "https://github.com/jqlang/jq/releases/download/jq-$JQ_VERSION/jq-linux-amd64"
    echo "$JQ_SHA256  $jq_tmp/bin/jq" | sha256sum -c --quiet -
    chmod 0755 "$jq_tmp" "$jq_tmp/bin/jq"
    mv -T "$jq_tmp" "$jq_dir" 2>/dev/null || rm -rf "$jq_tmp"
  fi
  echo "export PATH=\"$jq_dir/bin:\$PATH\"" >> "$BASH_ENV"
  echo "jq $JQ_VERSION from $jq_dir"
fi

# A -dev package for a runtime library that ships its .pc file in the -dev package.
for pkg in "$@"; do
  case "$pkg" in
    libnss3) dpkg -s libnss3-dev >/dev/null 2>&1 || want+=(libnss3-dev) ;;
  esac
done
[ ${#want[@]} -gt 0 ] || exit 0

. /etc/os-release
codename="${VERSION_CODENAME:?no VERSION_CODENAME in /etc/os-release}"
arch="$(dpkg --print-architecture)"
triplet="$(gcc -print-multiarch 2>/dev/null || true)"
[ -n "$triplet" ] || triplet="$(uname -m)-linux-gnu"
root="$cache/adea-debs/$codename"
mkdir -p "$root"

# The host's own apt indexes when they know the packages; otherwise a user-owned copy refreshed
# from the host's sources (signed, checked by apt against /etc/apt/trusted keys as usual).
apt_opts=()
candidates_known() {
  local pkg
  for pkg in "${want[@]}"; do
    # No grep -q on the pipe: it would close it early and pipefail would report apt-cache's SIGPIPE.
    [[ "$(apt-cache "${apt_opts[@]}" policy "$pkg" 2>/dev/null)" == *"Candidate: "[!\(]* ]] || return 1
  done
}
if ! candidates_known; then
  apt_opts=(-o "Dir::State::Lists=$root/apt-lists" -o "Dir::Cache=$root/apt-cache" -o Debug::NoLocking=1)
  mkdir -p "$root/apt-lists/partial" "$root/apt-cache/archives/partial"
  (
    flock 9
    apt-get "${apt_opts[@]}" update -qq
  ) 9> "$root/apt-lists.lock"
  candidates_known || { echo "apt knows no candidate for one of: ${want[*]}" >&2; exit 1; }
fi

# Exactly what a root install would add: the packages and their missing dependencies.
mapfile -t set < <(
  apt-get "${apt_opts[@]}" -s -qq --no-install-recommends install "${want[@]}" 2>/dev/null |
    sed -nE 's/^Inst ([^ ]+) (\[[^]]*\] )?\(([^ ]+) .*$/\1=\3/p' |
    sort -u
)
[ ${#set[@]} -gt 0 ] || { echo "apt resolved nothing to fetch for: ${want[*]}" >&2; exit 1; }
# The layout version is part of the key, so a change to how a tree is unpacked never reuses an old one.
key="$(printf '%s\n' layout-2 "${set[@]}" | sha256sum | cut -c1-16)"
prefix="$root/$key"

if [ ! -f "$prefix/.complete" ]; then
  tmp="$(mktemp -d "$root/.build.XXXXXX")"
  trap 'rm -rf "$tmp"' EXIT
  mkdir -p "$tmp/debs" "$tmp/root"
  specs=("${set[@]}")
  (cd "$tmp/debs" && apt-get "${apt_opts[@]}" download -qq "${specs[@]}")
  for spec in "${specs[@]}"; do
    name="${spec%%=*}"
    version="${spec#*=}"
    deb="$(ls "$tmp/debs/${name}_"*.deb)"
    expected="$(
      apt-cache "${apt_opts[@]}" show "$spec" |
        awk -v want="$arch" '/^Architecture:/ { a = $2 } /^SHA256:/ && (a == want || a == "all") { print $2; exit }'
    )"
    [ -n "$expected" ] || { echo "no SHA256 in the Packages index for $spec" >&2; exit 1; }
    echo "$expected  $deb" | sha256sum -c --quiet - || { echo "$spec does not match its index" >&2; exit 1; }
    dpkg-deb -x "$deb" "$tmp/root"
    echo "$name $version $expected" >> "$tmp/manifest"
  done
  rm -rf "$tmp/debs"
  # pkg-config files and absolute symlinks still name /usr: point them into the prefix. A relative
  # link to a file the host already has (libasound2-dev's libasound.so -> libasound.so.2.0.0, whose
  # libasound2t64 is installed and so not fetched) points at the host's copy instead.
  find "$tmp/root" -name '*.pc' -path '*/pkgconfig/*' -type f -exec \
    sed -i -E "s#^([A-Za-z_]+)=/usr(/|\$)#\\1=$prefix/root/usr\\2#" {} +
  find "$tmp/root" -type l | while read -r link; do
    target="$(readlink "$link")"
    case "$target" in
      /*) [ ! -e "$tmp/root$target" ] || ln -sfn "$prefix/root$target" "$link" ;;
      *)
        host="$(dirname "${link#"$tmp/root"}")/$target"
        [ -e "$link" ] || [ ! -e "$host" ] || ln -sfn "$host" "$link"
        ;;
    esac
  done
  chmod 0755 "$tmp"
  touch "$tmp/.complete"
  if mv -T "$tmp" "$prefix" 2>/dev/null; then
    echo "cached ${#set[@]} packages in $prefix"
  else
    echo "another job cached $prefix first; using it"
  fi
  trap - EXIT
  rm -rf "$tmp"
else
  echo "using cached $prefix"
fi
[ -f "$prefix/.complete" ] || { echo "$prefix is incomplete" >&2; exit 1; }
sed 's/^/  /' "$prefix/manifest"

usr="$prefix/root/usr"
{
  echo "export PATH=\"$usr/bin:\$PATH\""
  echo "export PKG_CONFIG_PATH=\"$usr/lib/$triplet/pkgconfig:$usr/share/pkgconfig\${PKG_CONFIG_PATH:+:\$PKG_CONFIG_PATH}\""
  echo "export CPATH=\"$usr/include:$usr/include/$triplet\${CPATH:+:\$CPATH}\""
  echo "export LIBRARY_PATH=\"$usr/lib/$triplet\${LIBRARY_PATH:+:\$LIBRARY_PATH}\""
  echo "export LD_LIBRARY_PATH=\"$usr/lib/$triplet\${LD_LIBRARY_PATH:+:\$LD_LIBRARY_PATH}\""
} >> "$BASH_ENV"
