#!/usr/bin/env bash
# Publish one platform's nightly build to the rolling `trunk-latest` prerelease.
#
#   publish-nightly.sh <platform> <file>
#
# Needs GH_TOKEN, GITHUB_REPOSITORY, GITHUB_RUN_NUMBER and GITHUB_SHA. The asset
# is named HyperHLE-<platform>-nightly-r<run>-<sha>.<ext>; the run number is what
# the in-app updater compares. Each platform keeps one asset, and a build never
# replaces a newer run's asset, so builds finishing out of order are harmless.
set -euo pipefail

export GH_REPO="${GH_REPO:-${GITHUB_REPOSITORY:?}}"
platform="$1"
file="$2"
tag="trunk-latest"
run="${GITHUB_RUN_NUMBER:?}"
sha="$(printf '%.7s' "${GITHUB_SHA:?}")"
base="$(basename "$file")"
ext=""
case "$base" in
    *.tar.gz) ext=".tar.gz" ;;
    *.*) ext=".${base##*.}" ;;
esac
prefix="HyperHLE-$platform-nightly-r"
name="$prefix$run-$sha$ext"

# Names of this platform's assets currently on the release.
platform_assets() {
    gh release view "$tag" --json assets --jq ".assets[].name | select(startswith(\"$prefix\"))" 2>/dev/null || true
}
newest_run() {
    platform_assets | sed -E "s/^$prefix([0-9]+)-.*/\1/" | sort -n | tail -n 1
}

notes="Nightly build: $(date -u '+%Y-%m-%d %H:%M') UTC ($sha)"

if ! gh release view "$tag" >/dev/null 2>&1; then
    gh release create "$tag" --target "$GITHUB_SHA" --title "HyperHLE nightly" \
        --notes "$notes" --prerelease --latest=false || true
fi

newest="$(newest_run)"
if [ -n "$newest" ] && [ "$newest" -gt "$run" ]; then
    echo "$platform: run $newest is newer than $run, not replacing"
    exit 0
fi

staged="$(mktemp -d)/$name"
cp "$file" "$staged"
gh release upload "$tag" "$staged" --clobber
platform_assets | while read -r old; do
    [ "$old" = "$name" ] || gh release delete-asset "$tag" "$old" --yes
done
gh release edit "$tag" --title "HyperHLE nightly" --notes "$notes" \
    --prerelease --latest=false

# ponytail: two runs uploading at once can both pass the check above; this
# re-check removes the older upload afterwards. No lock for a window of seconds.
newest="$(newest_run)"
if [ "$newest" -gt "$run" ]; then
    gh release delete-asset "$tag" "$name" --yes
fi
