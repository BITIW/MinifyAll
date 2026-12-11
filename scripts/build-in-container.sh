#!/usr/bin/env bash
# Internal worker, invoked by build-dist.sh inside the selected Distrobox.
set -euo pipefail
die() { printf 'build-in-container: %s\n' "$*" >&2; exit 1; }
target=all
toolchain=1.100.0
jobs=2
bootstrap=1
skip_tests=0
while (($#)); do
  (($# >= 2)) || die "Missing argument value"
  case "$1" in
    --target) target=$2 ;;
    --toolchain) toolchain=$2 ;;
    --jobs) jobs=$2 ;;
    --bootstrap) bootstrap=$2 ;;
    --skip-tests) skip_tests=$2 ;;
    *) die "Unknown internal argument: $1" ;;
  esac
  shift 2
done
case "$target" in all|linux|windows) ;; *) die "Invalid target" ;; esac
[[ $jobs =~ ^[1-9][0-9]*$ ]] || die "Invalid job count"
[[ $toolchain =~ ^[a-zA-Z0-9.+_-]+$ ]] || die "Invalid toolchain"
[[ $bootstrap =~ ^[01]$ && $skip_tests =~ ^[01]$ ]] || die "Invalid boolean option"
root=${MINIFYALL_ROOT:?Use scripts/build-dist.sh}
[[ -r "$root/Cargo.toml" ]] || die "Project not visible in build: put it in shared HOME or mount $root into the existing container"
[[ -f /run/.containerenv || -f /.dockerenv || -n ${CONTAINER_ID:-} ]] || die "This worker must run inside a container; use build-dist.sh"
cd -- "$root"
export CARGO_HOME="$root/.build/cargo"
export RUSTUP_HOME="$root/.build/rustup"
export CARGO_TARGET_DIR="$root/.build/target"
export CARGO_BUILD_JOBS="$jobs"
export CARGO_PROFILE_RELEASE_PANIC=unwind
export PATH="$CARGO_HOME/bin:$PATH"
if [[ ${RUSTFLAGS:-} == *panic=abort* || ${CARGO_ENCODED_RUSTFLAGS:-} == *panic=abort* ]]; then
  die "Remove panic=abort from Rust flags: codec panic recovery requires unwinding"
fi
mkdir -p -- "$root/.build"
admin() {
  if [[ $(id -u) == 0 ]]; then "$@"; else
    command -v sudo >/dev/null || die "sudo missing inside container; install build tools manually"
    sudo "$@"
  fi
}
if ((bootstrap)); then
  # Install into the container, never via the host's package manager.
  if command -v apt-get >/dev/null; then
    packages=(build-essential ca-certificates curl pkg-config python3)
    if [[ $target != linux ]]; then
      packages+=(gcc-mingw-w64-x86-64-posix binutils-mingw-w64-x86-64)
    fi
    missing=()
    for package in "${packages[@]}"; do
      if [[ $(dpkg-query -W -f='${Status}' "$package" 2>/dev/null || true) != 'install ok installed' ]]; then
        missing+=("$package")
      fi
    done
    if ((${#missing[@]})); then
      admin apt-get update
      admin env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "${missing[@]}"
    fi
  elif command -v dnf >/dev/null; then
    packages=(gcc gcc-c++ make ca-certificates curl pkgconf-pkg-config python3)
    [[ $target == linux ]] || packages+=(mingw64-gcc mingw64-binutils)
    admin dnf install -y "${packages[@]}"
  elif command -v pacman >/dev/null; then
    packages=(gcc make ca-certificates curl pkgconf python)
    [[ $target == linux ]] || packages+=(mingw-w64-gcc mingw-w64-binutils)
    # A full sync/upgrade avoids unsupported partial Arch upgrades.
    admin pacman -Syu --needed --noconfirm "${packages[@]}"
  else
    die "Unsupported package manager; prepare this container manually and use --no-bootstrap, or create a Debian/Ubuntu build container"
  fi
fi
for cmd in gcc make pkg-config python3; do
  command -v "$cmd" >/dev/null || die "Missing build tool: $cmd"
done
if [[ $target != linux ]]; then
  for cmd in x86_64-w64-mingw32-gcc x86_64-w64-mingw32-ar; do
    command -v "$cmd" >/dev/null || die "Missing MinGW tool: $cmd"
  done
fi
if [[ ! -x "$CARGO_HOME/bin/rustup" ]]; then
  ((bootstrap)) || die "Project Rust cache is not initialized; run once without --no-bootstrap"
  curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs -o "$root/.build/rustup-init.sh"
  sh "$root/.build/rustup-init.sh" -y --profile minimal --default-toolchain none --no-modify-path
fi
if ! rustup run "$toolchain" rustc --version >/dev/null 2>&1; then
  ((bootstrap)) || die "Toolchain $toolchain missing in isolated project cache"
  rustup toolchain install "$toolchain" --profile minimal
fi
host=$(rustup run "$toolchain" rustc -vV | awk '/^host:/ {print $2}')
[[ $host == x86_64-unknown-linux-gnu ]] || die "This distribution script currently targets Linux/Windows x64; container host is $host"
if [[ $target != linux ]]; then
  if ! rustup target list --installed --toolchain "$toolchain" | grep -Fxq x86_64-pc-windows-gnu; then
    ((bootstrap)) || die "Windows Rust target missing in cache"
    rustup target add --toolchain "$toolchain" x86_64-pc-windows-gnu
  fi
  export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
  export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc
  export AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar
fi
if ((!skip_tests)); then
  cargo "+$toolchain" test --locked --manifest-path "$root/Cargo.toml"
  python3 "$root/tests/test_distribution.py"
fi
package_args=()
if [[ $target != windows ]]; then
  cargo "+$toolchain" build --locked --release --target "$host" --manifest-path "$root/Cargo.toml"
  package_args+=(--linux-binary "$CARGO_TARGET_DIR/$host/release/MinifyAll")
fi
if [[ $target != linux ]]; then
  cargo "+$toolchain" build --locked --release --target x86_64-pc-windows-gnu --manifest-path "$root/Cargo.toml"
  package_args+=(--windows-binary "$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/release/MinifyAll.exe")
fi
tests_state=passed
((skip_tests == 0)) || tests_state=skipped
python3 "$root/scripts/package-dist.py" "${package_args[@]}" --toolchain "$toolchain" --tests-state "$tests_state" --build-method distrobox-mingw
printf '\nRelease distributions are in: %s/dist\n' "$root"
