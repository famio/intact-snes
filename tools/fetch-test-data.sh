#!/bin/sh
# Downloads third-party test data into .test-data/, which is never committed.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
DATA="$ROOT/.test-data"
W65816_COMMIT=307c63f5673c8c6b861c52f71ddb89212a227480
SPC700_COMMIT=67d15f492b2740964abd4efd1229e0ec9c342228
SNES_TEST_ROMS_COMMIT=74d232e21825ee8ac347244484676de45b95d256

mkdir -p "$DATA"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# SingleStepTests' cases for the two processors (2.7 GB unpacked, nearly all of it the 65816's).
if [ ! -d "$DATA/65816" ]; then
  git -C "$work" init -q 65816
  git -C "$work/65816" fetch -q --depth 1 https://github.com/SingleStepTests/65816.git "$W65816_COMMIT"
  git -C "$work/65816" checkout -q FETCH_HEAD
  mv "$work/65816/v1" "$DATA/65816"
fi

if [ ! -d "$DATA/spc700" ]; then
  git -C "$work" init -q spc700
  git -C "$work/spc700" fetch -q --depth 1 https://github.com/SingleStepTests/spc700.git "$SPC700_COMMIT"
  git -C "$work/spc700" checkout -q FETCH_HEAD
  mv "$work/spc700/v1" "$DATA/spc700"
fi

# The higan/ares collection of SNES test ROMs (paulb-nl's frame timing test, blargg's, byuu's
# and others'), most of them self-checking.
if [ ! -d "$DATA/snes-test-roms" ]; then
  git -C "$work" init -q snes-test-roms
  git -C "$work/snes-test-roms" fetch -q --depth 1 https://gitlab.com/higan/snes-test-roms.git "$SNES_TEST_ROMS_COMMIT"
  git -C "$work/snes-test-roms" checkout -q FETCH_HEAD
  rm -rf "$work/snes-test-roms/.git"
  mv "$work/snes-test-roms" "$DATA/snes-test-roms"
fi
