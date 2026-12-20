#!/usr/bin/env bash
# Publish the accepted bundle from the working directory. GH_REPO selects the repository.
set -euo pipefail
tag=${1:?tag}
commit=${2:?commit OID}
files=(SHA256SUMS install.sh nyx-llm-linux-arm64 nyx-llm-linux-x86_64 nyx-llm-macos-arm64)
sha256sum --check SHA256SUMS
test "$(gh api "repos/$GH_REPO/commits/$tag" --jq .sha)" = "$commit"
# A failed upload can leave a draft. Discover its original ID before retrying.
records=$(gh api --paginate "repos/$GH_REPO/releases?per_page=100" --jq '.[] | [.tag_name, .draft] | @tsv')
state=$(awk -F '\t' -v tag="$tag" '$1==tag {print $2}' <<<"$records")
if [ -z "$state" ]; then
    gh release create "$tag" --draft --target "$commit" --verify-tag --generate-notes
    state=true
fi
if [ "$state" = true ]; then
    gh release upload "$tag" --clobber "${files[@]}"
fi

verify_assets() {
    local actual
    actual=$(gh release view "$tag" --json assets --jq '.assets[] | .name' | sort)
    test "$actual" = "$(printf '%s\n' "${files[@]}" | sort)"
    gh release download "$tag" --dir "$retrieved" --clobber
    for file in "${files[@]}"; do cmp "$file" "$retrieved/$file"; done
}
retrieved=$(mktemp -d)
trap 'rm -rf "$retrieved"' EXIT
verify_assets
if [ "$state" = true ]; then
    flags=()
    if [[ "$tag" == *-rc.* ]]; then flags=(--prerelease --latest=false); fi
    gh release edit "$tag" --draft=false "${flags[@]}"
fi
test "$(gh release view "$tag" --json isDraft --jq .isDraft)" = false
verify_assets
