#!/usr/bin/env bash
# Host-side entry point. The container name is intentionally always "build".
set -euo pipefail
usage() {
  cat <<'HELP'
Usage: ./scripts/build-dist.sh [options]

Build release distributions for Linux x64 and Windows x64 in Distrobox "build".
Create "build" if absent; reuse it if present. Never remove/recreate a container.

  --target all|linux|windows  Targets to build (default: all)
  --image IMAGE              Image used ONLY when creating build
                             (default: docker.io/library/debian:bookworm)
  --toolchain VERSION        Rust toolchain (default: 1.100.0)
  --jobs N                   Cargo parallel jobs (default: 2)
  --skip-tests               Skip native Linux Rust tests
  --no-bootstrap             Do not install packages, Rust, or target components
  -h, --help                 Show this help

Requires Linux, Distrobox, and a working rootless Podman or Docker installation.
Rust/cache/targets: .build/ inside project. Outputs: dist/.
Cross-compiles Windows with MinGW GCC; does not run the Windows executable.
HELP
}
die() { printf 'build-dist: %s\n' "$*" >&2; exit 1; }
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
target=all
image=docker.io/library/debian:bookworm
toolchain=1.100.0
jobs=2
skip_tests=0
bootstrap=1
while (($#)); do
  case "$1" in
    --target|--image|--toolchain|--jobs)
      (($# >= 2)) || die "Missing value for $1"
      case "$1" in
        --target) target=$2 ;;
        --image) image=$2 ;;
        --toolchain) toolchain=$2 ;;
        --jobs) jobs=$2 ;;
      esac
      shift 2 ;;
    --skip-tests) skip_tests=1; shift ;;
    --no-bootstrap) bootstrap=0; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "Unknown argument: $1 (see --help)" ;;
  esac
done
case "$target" in all|linux|windows) ;; *) die "Invalid target: $target" ;; esac
[[ $jobs =~ ^[1-9][0-9]*$ ]] || die "--jobs must be a positive integer"
[[ $toolchain =~ ^[a-zA-Z0-9.+_-]+$ ]] || die "Invalid --toolchain"
[[ $(uname -s) == Linux ]] || die "Run this script on Linux (Windows is a cross target)"
[[ $root != *:* ]] || die "Move project to a path without ':' (container bind mount syntax)"
command -v distrobox >/dev/null || die "Install Distrobox first: https://distrobox.it/"
listing=$(distrobox list --no-color) || die "Cannot list containers; check Podman/Docker"
if printf '%s\n' "$listing" | awk -F'|' 'NF>=2 {gsub(/^[ \t]+|[ \t]+$/, "", $2); if ($2=="build") found=1} END {exit !found}'; then
  printf 'Using existing Distrobox: build\n'
else
  printf 'Creating Distrobox build from %s\n' "$image"
  distrobox create --yes --name build --image "$image" --volume "$root:$root:rw"
fi
# Arguments and paths remain distinct argv entries, including paths with spaces.
distrobox enter --name build -- /usr/bin/env \
  "MINIFYALL_ROOT=$root" \
  /bin/bash "$root/scripts/build-in-container.sh" \
  --target "$target" --toolchain "$toolchain" --jobs "$jobs" \
  --bootstrap "$bootstrap" --skip-tests "$skip_tests"
