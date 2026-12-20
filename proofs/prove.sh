#!/usr/bin/env bash
# Prove src/rules.rs with Verus, then plant one break at a time and require Verus to refuse it.
# Linux x86-64. Verus is downloaded at a fixed version and checksum. One command, the same in CI.
set -euo pipefail
cd "$(dirname "$0")/.."
VERUS_VERSION=0.2026.11.29.f823b28
VERUS_SHA256=1cb9ec46bb68674a46697f1abb50b2471eda7bd91604cc5fca616821678acb16
export RUSTUP_TOOLCHAIN=1.100.0
MIN_VERIFIED=30   # a run that proves less has lost something
BREAKS=54
TOOLS=${ONELANE_PROOF_TOOLS:-$HOME/.cache/onelane-proofs}
V="$TOOLS/$VERUS_VERSION/verus-x86-linux"
if [ ! -x "$V/verus" ]; then
  mkdir -p "$TOOLS/$VERUS_VERSION"
  zip="$TOOLS/$VERUS_VERSION/verus.zip"
  curl -fsSL --retry 3 -o "$zip" "https://github.com/verus-lang/verus/releases/download/release%2F$VERUS_VERSION/verus-$VERUS_VERSION-x86-linux.zip"
  echo "$VERUS_SHA256  $zip" | sha256sum -c -
  python3 -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' "$zip" "$TOOLS/$VERUS_VERSION"
  chmod +x "$V"/{verus,rust_verify,z3}
  rm -f "$zip"
fi
verus() { "$V/verus" --crate-type lib --edition 2021 --no-cheating "$1" 2>&1; }

if grep -nE '\b(assume|admit)\(|external_body|assume_specification|verifier::external' src/rules.rs; then
  echo "a trusted item in the rules"; exit 1
fi
out=$(verus src/rules.rs) || { echo "$out" | tail -60; exit 1; }
n=$(echo "$out" | sed -nE 's/^verification results:: ([0-9]+) verified, 0 errors.*/\1/p')
echo "${n:-0} verified, 0 errors"
[ "${n:-0}" -ge "$MIN_VERIFIED" ] || { echo "expected at least $MIN_VERIFIED"; exit 1; }

work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
python3 proofs/breaks.py src/rules.rs "$work"
check() { # one planted file: caught only when Verus ran and reported a failed proof
  local o; o=$(verus "$1") || true
  if echo "$o" | grep -qE 'verification results:: [0-9]+ verified, [1-9][0-9]* errors'; then echo "refused   $(basename "$1" .rs)"
  else echo "SURVIVED  $(basename "$1" .rs)"; echo "$o" | tail -15; fi
}
export -f check verus; export V
printf '%s\n' "$work"/*.rs | xargs -P "${PROOF_JOBS:-2}" -I{} bash -c 'check "$1"' _ {} | tee "$work/log"
caught=$(grep -c '^refused' "$work/log" || true)
echo "$caught of $BREAKS planted breaks refused"
[ "$caught" = "$BREAKS" ] && ! grep -q '^SURVIVED' "$work/log"
