#!/usr/bin/env bash
# Regenerate the UI font files under ui/fonts/ from upstream Ioskeley Mono.
#
# The control panel embeds Ioskeley Mono so every install renders the same
# face, but a stock file is 1.3 MB because it covers thousands of glyphs the
# interface never draws. This script cuts each face down to Latin and
# general punctuation, which is what the .slint text and most device names
# are written in. Text outside those blocks, such as a device name in
# another script, is drawn by whatever system font can supply the glyph.
#
# The unhinted upstream files are the source: Slint's renderer does not
# execute TrueType hinting, so the instructions would be dead weight. Every
# layout feature is stripped as well, and NL is the family without
# ligatures, so the glyphs are the ones upstream means to be used that way.
#
# Rerun after bumping VERSION below, then commit ui/fonts/ and update the
# Ioskeley Mono entry in THIRD-PARTY.md.
#
#     ./packaging/subset-fonts.sh
#
# Run from anywhere inside the repository.

set -euo pipefail

die() { echo "subset-fonts: $*" >&2; exit 1; }

# The subsetter and the unpacker exist for this script alone, so they are
# fetched on demand rather than carried in the dev shell for a file
# regenerated about once a year. Re-exec instead of wrapping each call:
# every step below has to run against the same environment, and one
# invocation is one evaluation.
if [[ -z "${SUBSET_FONTS_TOOLING:-}" ]]; then
    self=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)/$(basename -- "${BASH_SOURCE[0]}")
    command -v nix >/dev/null || die "nix is not on PATH; it supplies pyftsubset and unzip"
    export SUBSET_FONTS_TOOLING=1
    exec nix shell \
        nixpkgs#python3Packages.fonttools \
        nixpkgs#unzip \
        nixpkgs#curl \
        nixpkgs#git \
        --command "$self" "$@"
fi

VERSION=2.2.0
ARCHIVE="IoskeleyMono-NL.zip"
URL="https://github.com/ahatem/IoskeleyMono/releases/download/v$VERSION/$ARCHIVE"
SHA256=1891c98f696f4eabca2486ec6da1aa5576aa936fda5f3ef24b360b49e8e58948

# Every weight and style the .slint files ask for. A request Slint cannot
# satisfy exactly is answered with the nearest face in the family and never
# with a synthesized one, so a face missing here is not a fallback but a
# silently wrong render: without Medium, 500 arrives as Regular.
FACES=(Regular Medium SemiBold)

# Basic Latin and Latin-1, Latin Extended-A, General Punctuation.
UNICODES="U+0000-017F,U+2000-206F"

for tool in pyftsubset curl unzip sha256sum git; do
    command -v "$tool" >/dev/null || die "$tool is not on PATH"
done

cd "$(git rev-parse --show-toplevel)"

# A font bump moves no lockfile, so the release checklist's THIRD-PARTY.md
# reconcile never fires for one. Checked here instead, before anything is
# written: a notice that names the wrong version is worse than none.
grep -q "^## Ioskeley Mono $VERSION " THIRD-PARTY.md \
    || die "THIRD-PARTY.md does not name Ioskeley Mono $VERSION; update its entry first"

out=ui/fonts
mkdir -p "$out"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

echo "fetching $URL"
curl -sSfL -o "$work/$ARCHIVE" "$URL"
echo "$SHA256  $work/$ARCHIVE" | sha256sum -c --quiet \
    || die "checksum mismatch for $ARCHIVE; update SHA256 only after verifying the release"

for face in "${FACES[@]}"; do
    src="IoskeleyMonoNL-$face.ttf"
    unzip -q -o -j "$work/$ARCHIVE" "Normal/Unhinted/$src" -d "$work"
    # The subsetter keeps name IDs 0-6 and drops the rest. 13 and 14 are the
    # OFL notice and the license URL: THIRD-PARTY.md carries both for the
    # binary, but a font file that leaves the tree on its own should still
    # say what it is licensed under. 16 is the typographic family, and it is
    # load-bearing here — Medium and Semibold spell name ID 1 "Ioskeley Mono
    # NL Medium" and "Ioskeley Mono NL Semibold", so only 16 puts them in
    # the family the interface names. 17 keeps the matching subfamily.
    pyftsubset "$work/$src" \
        --unicodes="$UNICODES" \
        --layout-features='' \
        --no-hinting \
        --name-IDs+=13,14,16,17 \
        --output-file="$out/$src"
    printf '%s: %d KB\n' "$out/$src" "$(( $(stat -c %s "$out/$src") / 1024 ))"
done
