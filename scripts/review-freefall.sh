#!/usr/bin/env bash
# Usage from the WinDive checkout: [DEMONSTRATE=true] bash scripts/review-freefall.sh NEW_OUTPUT_DIR
# All remote objects stay in a throwaway bare repository. Only data leaves it.
set -Eeuo pipefail
export LC_ALL=C GIT_TERMINAL_PROMPT=0 GIT_ALLOW_PROTOCOL=https
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_NO_REPLACE_OBJECTS=1
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES
unset GIT_CONFIG_COUNT GIT_CONFIG_PARAMETERS GIT_ASKPASS SSH_ASKPASS
url=https://github.com/walidboulanouar/freefall
pin=clients/windows/desktop/freefall-reviewed.txt
out=${1:?Specify a new output directory}
mkdir -- "$out"
out=$(cd "$out" && pwd -P)
report="$out/report.md"
note() {
    printf '%s\n' "$@" >> "$report"
    if [[ -n ${GITHUB_STEP_SUMMARY:-} ]]; then
        printf '%s\n' "$@" >> "$GITHUB_STEP_SUMMARY"
    fi
}
fail() {
    note "" "**Review incomplete. $1**"
    echo "::error::$1" >&2
    exit 1
}
note "# Freefall upstream review" ""
trap 'fail "Command failed at line $LINENO. Check the job log before using any output."' ERR
root=$(git rev-parse --show-toplevel)
# CI always checks its exact HEAD. A local maintainer can compare a different
# committed WinDive snapshot without touching a dirty index or working tree.
snapshot=$(git rev-parse --verify --end-of-options "${2:-HEAD}^{commit}")
old=$(git show "$snapshot:$pin")
old=${old%$'\r'}
[[ $old =~ ^[0-9a-f]{40}$ ]] || fail "The reviewed revision must be one full commit ID."
note "WinDive snapshot $snapshot" "" "Reviewed Freefall commit [$old]($url/commit/$old)" ""

scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
bare="$scratch/upstream.git"
git init --quiet --bare --template= "$bare"
upstream() {
    git -C "$bare" -c core.hooksPath=/dev/null -c http.followRedirects=false \
        -c fetch.fsckObjects=true -c core.autocrlf=false "$@"
}
fetch() {
    upstream fetch --quiet --no-tags --no-recurse-submodules --no-auto-maintenance "$url.git" "$1"
}
# Pin the actual fetched head, even if main advances while the job runs.
fetch refs/heads/main:refs/heads/main
new=$(upstream rev-parse --verify 'refs/heads/main^{commit}')
[[ $new =~ ^[0-9a-f]{40}$ ]] || fail "Invalid upstream main revision."
note "Fetched Freefall main [$new]($url/commit/$new)" "" \
    "No upstream checkout, code execution, merge or release. Inspect patches before porting changes." ""
if ! upstream cat-file -e "$old^{commit}" 2>/dev/null; then
    # A force push may have removed the old object from the history of main.
    fetch "$old" || fail "The previous revision is no longer available. Verify the history manually."
fi
[[ $(upstream cat-file -t "$old") == commit ]] || fail "The reviewed object is not a commit."

# Include the shared Windows library, its tests, transitive Rust crates and
# workspace/build metadata. Exclude WinDive itself and upstream entry points.
shared=(
    clients/Cargo.toml clients/Cargo.lock clients/core clients/protocol
    clients/windows/Cargo.toml clients/windows/build.rs clients/windows/src clients/windows/tests
    ':(exclude)clients/windows/src/windive'
    ':(exclude)clients/windows/src/bin'
    ':(exclude)clients/windows/src/main.rs'
)
diff_args=(--no-ext-diff --no-textconv --no-renames --ignore-submodules=none)
make_patch() {
    local target=$1
    shift
    upstream diff "${diff_args[@]}" --binary --full-index --src-prefix=a/ --dst-prefix=b/ \
        "$from" "$to" -- "$@" > "$scratch/current.patch"
    if [[ -s "$scratch/current.patch" ]]; then
        GIT_INDEX_FILE="$scratch/base.index" upstream apply --cached --check --whitespace=nowarn \
            "$scratch/current.patch" 2>"$dir/$target-errors.txt" ||
            fail "Patch validation against the upstream base failed."
        rm -f -- "$dir/$target-errors.txt"
    fi
    mv -- "$scratch/current.patch" "$dir/$target.patch"
}
compare() {
    local from=$1 to=$2 dir="$out/$3" count status
    mkdir -- "$dir"
    count=$(upstream rev-list --count "$from..$to")
    note "## $3" "" "[$from to $to]($url/compare/$from...$to)" "" \
        "Commits reachable only from the target: $count. Patches compare the exact endpoint trees." ""
    upstream rev-list --reverse "$from..$to" > "$dir/commits.txt"
    upstream diff "${diff_args[@]}" --name-status "$from" "$to" > "$dir/changes.txt"
    upstream diff "${diff_args[@]}" --name-status "$from" "$to" -- "${shared[@]}" > "$dir/shared-changes.txt"
    note "Changed paths: $(wc -l < "$dir/changes.txt") total, $(wc -l < "$dir/shared-changes.txt") in the shared scope." ""
    GIT_INDEX_FILE="$scratch/base.index" upstream read-tree "$from"
    make_patch full
    make_patch shared "${shared[@]}"
    if [[ ! -s "$dir/full.patch" ]]; then
        note "The two trees are identical." ""
    else
        note "The full binary-capable patch passed git apply --check on the Freefall base." ""
    fi
    if [[ ! -s "$dir/shared.patch" ]]; then
        note "No changes to the shared Windows library, core, protocol or build files." ""
        return
    fi
    # Test against a private index populated from the committed WinDive tree.
    # --cached --check avoids worktree filters, hooks and writes to user files.
    local index="$scratch/windive.index"
    GIT_INDEX_FILE="$index" git -C "$root" read-tree "$snapshot"
    if GIT_INDEX_FILE="$index" git -C "$root" apply --cached --check --whitespace=nowarn \
            "$dir/shared.patch" 2>"$dir/applicability.txt"; then
        printf '%s\n' "Applies cleanly to $snapshot" > "$dir/applicability.txt"
        note "The shared patch applies to WinDive. Compilation and runtime still need review." ""
    else
        status=$?
        [[ $status == 1 ]] || fail "Git failed while checking the WinDive snapshot."
        note "The shared patch needs manual adaptation. See $3/applicability.txt." ""
    fi
}

rewritten=false
if [[ $old == "$new" ]]; then
    note "Already reviewed. No new commits or patches." ""
else
    if upstream merge-base --is-ancestor "$old" "$new"; then
        echo "::warning::New Freefall commits downloaded. See the job summary. Run manually with patches enabled for an archive."
    else
        status=$?
        [[ $status == 1 ]] || fail "Could not determine upstream ancestry."
        rewritten=true
        note "**Freefall main was rewound or diverged. Treat the endpoint diff as diagnostic only.**" ""
    fi
    compare "$old" "$new" pending
fi
if [[ ${DEMONSTRATE:-false} == true ]]; then
    parent=$(upstream rev-parse --verify "$old^1")
    note "The following replay uses a historical pair. It is not a pending update." ""
    compare "$parent" "$old" historical-replay
fi
[[ $rewritten == false ]] || fail "Non-fast-forward Freefall history. Verify the pinned commit manually."
