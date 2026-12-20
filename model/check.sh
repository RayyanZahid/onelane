#!/bin/sh
# Check the queue model, every deliberate fault, and where the code differs from
# the model. Linux x64 with curl, git, python3 and (for the code) cargo.
#
#   sh model/check.sh                the small sizes and every fault
#   sh model/check.sh only NAME ...  these runs, see `python3 model/check.py --list-large`
#   sh model/check.sh code           the code of this checkout
#   sh model/check.sh code 0.7.0     an old version, or 0.4.0: the cases must find its faults
#
# The code is built in a copy. Java and TLC are downloaded once into
# $ONELANE_MODEL_TOOLS (default model/.tools), with fixed versions and checksums.
# Nothing is installed system-wide. TLC uses $TLC_WORKERS workers and $TLC_HEAP GB
# of memory, 2 and 2 unless set.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
what=${1:-small}
[ $# -eq 0 ] || shift
tools=${ONELANE_MODEL_TOOLS:-$here/.tools}
mkdir -p "$tools/jre"
case $what in
small | only)
  [ "$what" = small ] || set -- --only "$@"
  cd "$tools"
  [ -f tla2tools.jar ] || curl -fsSL --retry 3 -o tla2tools.jar \
    https://github.com/tlaplus/tlaplus/releases/download/v1.8.0/tla2tools.jar
  [ -f jre.tar.gz ] || curl -fsSL --retry 3 -o jre.tar.gz \
    https://github.com/adoptium/temurin21-binaries/releases/download/jdk-21.0.13.1%2B2/OpenJDK21U-jre_x64_linux_hotspot_21.0.13.1_2.tar.gz
  sha256sum -c - <<'SUMS'
b6cd3c359d6b9f5ee8af6699fb8e0e87606cbbff644954fbe79fd8f4b68da6f7  tla2tools.jar
18f44fab9065217f3ba61d0eef8a7b5f3c3713aa7293001b0d4ac10ede3850f0  jre.tar.gz
SUMS
  [ -x jre/bin/java ] || tar xzf jre.tar.gz -C jre --strip-components=1
  exec nice -n 10 python3 "$here/check.py" --java "$tools/jre/bin/java" --jar "$tools/tla2tools.jar" \
    --workers "${TLC_WORKERS:-2}" --heap "${TLC_HEAP:-2}" "$@"
  ;;
code)
  version=${1:-0.7.1}
  build=$tools/build-$version
  rm -rf "$build/src" && mkdir -p "$build"
  case $version in
  0.4.0) git -C "$here/.." archive f140ab3 src Cargo.toml > "$build/src.tar" ;;
  0.7.0) git -C "$here/.." archive 8d80d43 src Cargo.toml Cargo.lock rust-toolchain.toml > "$build/src.tar" ;;
  *) for f in src Cargo.toml Cargo.lock rust-toolchain.toml; do cp -R "$here/../$f" "$build/"; done ;;
  esac
  [ ! -f "$build/src.tar" ] || tar xf "$build/src.tar" -C "$build"
  (cd "$build" && PATH=$PATH:$HOME/.cargo/bin nice -n 10 cargo build -q -j2)
  exec nice -n 10 python3 "$here/code_differences.py" "$build/target/debug/onelane" --as "$version"
  ;;
*) sed -n 2,14p "$0" >&2; exit 2 ;;
esac
