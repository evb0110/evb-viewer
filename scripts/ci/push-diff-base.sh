#!/usr/bin/env bash
# Prints the commit a push run should diff from.
#
# Skipping a lane claims the base already proved it, so the base has to be
# a commit whose push run actually succeeded. A cancelled, unfinished, or
# failed run proves nothing, and diffing from a failed run lets a red lane
# stay skipped on every later commit that does not touch its paths, which
# turns a broken tree into a green `gates_ok`. Starting at the push event's
# `before` commit, intersect its first-parent history (up to 30 commits) with
# completed successful push runs of this workflow on the current branch in one
# API query. When no such commit is in reach (or for a new ref with an empty or
# all-zero `before`), emit `unavailable-push-base` so the classifier fails open
# and selects every job.
#
# A merged pull request proves itself. When the head is a merge of the proved
# `before` commit and a pull request head that contains it, with the same tree
# as that head, or a merge/squash/rebase commit whose exact merged tree matches
# a passing pull request receipt for the sole PR merged into the current branch,
# the run covered the applicable PR gates for the changes since the proved base.
# When intermediate pushes on the current branch were coalesced before their own
# push run completed, chain the same proof step by step across the first-parent
# merges from the nearest green ancestor (up to 10 commits and 25 API calls),
# refusing to skip past any intermediate merge that requires Rust reruns.
# The script prints the head itself so the classifier reuses the applicable PR
# gates, keeps policy and `build_wasm` for publication and the main WASM cache,
# and reruns only Rust shards or the catastrophe oracle not already proved on
# that tree. An in-flight `before` run is never accepted as proved.
#
# GitHub clears `.pull_requests` to `[]` on `pull_request` workflow runs after
# a pull request merges and its branch is deleted, so the target branch binding
# is verified through `commits/<sha>/pulls` instead of `.pull_requests[]`, and
# a `pull_request` run must show successful `Changed Area Detection
# (base:<branch>)` and `gates_ok` jobs in the same run. This excludes runs
# against a different base branch.
#
# Usage: push-diff-base.sh [--ancestor-only] [--proof-file <path>] <before-sha> <head-sha> [workflow-file]
set -euo pipefail

ancestor_only=0
proof_file=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --ancestor-only)
            ancestor_only=1
            shift
            ;;
        --proof-file)
            if [ "$#" -lt 2 ] || [ -z "$2" ]; then
                printf 'push-diff-base.sh: --proof-file requires a path\n' >&2
                exit 2
            fi
            proof_file="$2"
            shift 2
            ;;
        --)
            shift
            break
            ;;
        *)
            break
            ;;
    esac
done

before_sha="$1"
head_sha="$2"
workflow_file="${3:-ci.yml}"

if [ -n "$proof_file" ]; then
    rm -f "$proof_file"
fi

if [ -z "$before_sha" ] || [ "$before_sha" = "0000000000000000000000000000000000000000" ]; then
    printf '%s\n' 'unavailable-push-base'
    exit 0
fi

if [ -z "${GITHUB_REPOSITORY:-}" ] || [ -z "${GITHUB_REF_NAME:-}" ]; then
    printf '%s\n' 'unavailable-push-base'
    exit 0
fi

ancestors="$(git rev-list --first-parent -n 30 "$before_sha" 2>/dev/null || true)"
if [ -z "$ancestors" ]; then
    printf '%s\n' 'unavailable-push-base'
    exit 0
fi

passing_push_shas="$(gh api --method GET \
    "repos/${GITHUB_REPOSITORY}/actions/workflows/${workflow_file}/runs" \
    -f event=push \
    -f branch="${GITHUB_REF_NAME}" \
    -f per_page=100 \
    --jq '.workflow_runs[] | select(.status == "completed" and .conclusion == "success") | .head_sha' 2>/dev/null)" || {
    # The API is unreachable, so no base can be trusted to have proved anything.
    printf '%s\n' 'unavailable-push-base'
    exit 0
}

base_sha=""
while IFS= read -r candidate; do
    [ -n "$candidate" ] || continue
    if printf '%s\n' "$passing_push_shas" | grep -Fxq "$candidate" \
        && git merge-base --is-ancestor "$candidate" "$head_sha" 2>/dev/null; then
        base_sha="$candidate"
        break
    fi
done <<< "$ancestors"

if [ -z "$base_sha" ]; then
    printf '%s\n' 'unavailable-push-base'
    exit 0
fi

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"

MAX_CHAIN_COMMITS=20
MAX_API_CALLS=60
api_calls=1

reserve_api_call() {
    if [ "$api_calls" -ge "$MAX_API_CALLS" ]; then
        return 1
    fi
    api_calls=$((api_calls + 1))
    return 0
}

write_proof_file() {
    if [ -n "$proof_file" ]; then
        printf '%s %s %s\n' "$1" "$2" "$3" > "$proof_file"
    fi
}

step_touches_wasm_inputs() {
    local step_before="$1"
    local step_head="$2"
    local changed=""
    changed="$(git diff --no-renames --name-only "$step_before" "$step_head" 2>/dev/null)" || return 0
    while IFS= read -r file; do
        [ -n "$file" ] || continue
        case "$file" in
            native/* | public/wasm/* | resources/wasm/* | public/fonts/annotation/* | .cargo/* | rust-toolchain.toml | \
                packages/contracts/annotationFontCoverage.json | packages/contracts/text_markup_stroke.rs | scripts/*wasm* | scripts/lib/build-environment.mjs | \
                scripts/native-build-id.mjs)
                return 0
                ;;
        esac
    done <<< "$changed"
    return 1
}

step_safe_for_prefix() {
    local step_before="$1"
    local step_head="$2"
    local step_proof_file="$3"
    local selection_json=""
    selection_json="$(node "${SCRIPT_DIR}/classify-changed-areas.mjs" --event=push --base="$step_before" --head="$step_head" 2>/dev/null)" || return 1
    if jq -e '(.desktopFocus != true) or (.selected | index("build_wasm")) != null' <<<"$selection_json" >/dev/null 2>&1; then
        if step_touches_wasm_inputs "$step_before" "$step_head"; then
            return 1
        fi
    fi
    if jq -e '(.selected | index("rust")) == null and (.selected | index("scan_cleanup_catastrophe")) == null' <<<"$selection_json" >/dev/null 2>&1; then
        return 0
    fi
    # If the intermediate merge selected Rust (for example ci.yml or package.json
    # hitting selectAll), allow advancing past it only when its verified PR receipt
    # proved every required Rust shard and catastrophe oracle on this exact tree.
    [ -f "$step_proof_file" ] || return 1
    local proof_run_id="" proof_run_attempt="" proof_pr_head_sha="" head_tree_sha="" proved_rust_json="" remaining_json=""
    read -r proof_run_id proof_run_attempt proof_pr_head_sha < "$step_proof_file" || return 1
    [ -n "$proof_run_id" ] && [ -n "$proof_run_attempt" ] && [ -n "$proof_pr_head_sha" ] || return 1
    head_tree_sha="$(git rev-parse "${step_head}^{tree}" 2>/dev/null)" || return 1
    if [ $((api_calls + 4)) -gt "$MAX_API_CALLS" ]; then
        return 1
    fi
    api_calls=$((api_calls + 4))
    proved_rust_json="$(node "${SCRIPT_DIR}/exact-head-receipt.mjs" --read-rust-proof \
        --repo "$GITHUB_REPOSITORY" \
        --workflow "$workflow_file" \
        --base-ref "$GITHUB_REF_NAME" \
        --pr-head-sha "$proof_pr_head_sha" \
        --head-sha "$step_head" \
        --head-tree-sha "$head_tree_sha" \
        --run-id "$proof_run_id" \
        --run-attempt "$proof_run_attempt" 2>/dev/null)" || return 1
    remaining_json="$(node "${SCRIPT_DIR}/classify-changed-areas.mjs" --event=push --base="$step_head" --head="$step_head" --proved-rust="$proved_rust_json" 2>/dev/null)" || return 1
    jq -e '(.selected | index("rust")) == null and (.selected | index("scan_cleanup_catastrophe")) == null' <<<"$remaining_json" >/dev/null 2>&1
}

merged_tree_passed() {
    local step_before="$1"
    local step_head="$2"
    local target_proof_file="$3"
    local pr_head_sha head_tree_sha fast_forward_tree matched_pr passing_runs run_event run_id run_attempt expected_job matched_jobs
    [ "$(git rev-parse --verify --quiet "${step_head}^1" 2>/dev/null || true)" = "$step_before" ] || return 1
    head_tree_sha="$(git rev-parse "${step_head}^{tree}" 2>/dev/null)" || return 1
    pr_head_sha="$(git rev-parse --verify --quiet "${step_head}^2" 2>/dev/null || true)"

    fast_forward_tree=0
    if [ -n "$pr_head_sha" ]; then
        if [ "$head_tree_sha" = "$(git rev-parse "${pr_head_sha}^{tree}" 2>/dev/null || true)" ] \
            && git merge-base --is-ancestor "$step_before" "$pr_head_sha" 2>/dev/null; then
            fast_forward_tree=1
        fi

        reserve_api_call || return 1
        matched_pr="$(HEAD_SHA="$step_head" PR_HEAD_SHA="$pr_head_sha" gh api --method GET \
            "repos/${GITHUB_REPOSITORY}/commits/${step_head}/pulls" \
            -f per_page=20 \
            --jq '[.[] | select(.merged_at != null and .merge_commit_sha == env.HEAD_SHA and .head.sha == env.PR_HEAD_SHA and .base.ref == env.GITHUB_REF_NAME)] | length' 2>/dev/null)" || return 1
        if [ "${matched_pr:-0}" -eq 0 ]; then
            reserve_api_call || return 1
            matched_pr="$(HEAD_SHA="$step_head" PR_HEAD_SHA="$pr_head_sha" gh api --method GET \
                "repos/${GITHUB_REPOSITORY}/commits/${pr_head_sha}/pulls" \
                -f per_page=20 \
                --jq '[.[] | select(.merged_at != null and .merge_commit_sha == env.HEAD_SHA and .head.sha == env.PR_HEAD_SHA and .base.ref == env.GITHUB_REF_NAME)] | length' 2>/dev/null)" || return 1
        fi
        [ "${matched_pr:-0}" -gt 0 ] || return 1
    else
        # Single-parent squash or rebase merge: require exactly one matching merged PR
        # across all pages and always verify the merged tree through --verify-main-merge.
        reserve_api_call || return 1
        pr_head_sha="$(gh api --method GET --paginate --slurp \
            "repos/${GITHUB_REPOSITORY}/commits/${step_head}/pulls" \
            -f per_page=100 2>/dev/null | HEAD_SHA="$step_head" jq -r \
            'flatten(1) | map(select(.merged_at != null and .merge_commit_sha == env.HEAD_SHA and .base.ref == env.GITHUB_REF_NAME)) | if length == 1 then (.[0].head.sha // "") else "" end' 2>/dev/null)" || return 1
        [[ "$pr_head_sha" =~ ^[a-f0-9]{40}$ ]] || return 1
    fi

    reserve_api_call || return 1
    passing_runs="$(gh api --method GET \
        "repos/${GITHUB_REPOSITORY}/actions/workflows/${workflow_file}/runs" \
        -f head_sha="$pr_head_sha" \
        -f per_page=20 \
        --jq '.workflow_runs[] | select(.status == "completed" and .conclusion == "success" and ((.event == "push") or (.event == "pull_request" and .head_repository.id != null and .head_repository.id == .repository.id))) | "\(.event) \(.id) \(.run_attempt // 1)"' 2>/dev/null)" || return 1
    local need_full_desktop="true"
    local step_selection_json=""
    step_selection_json="$(node "${SCRIPT_DIR}/classify-changed-areas.mjs" --event=push --base="${step_head}^1" --head="$step_head" 2>/dev/null || true)"
    if [ -n "$step_selection_json" ] && jq -e '.desktop_scope == "neutral"' <<<"$step_selection_json" >/dev/null 2>&1; then
        need_full_desktop="false"
    fi
    expected_job="Changed Area Detection (base:${GITHUB_REF_NAME})"
    while IFS=' ' read -r run_event run_id run_attempt; do
        [ -n "$run_event" ] || continue
        if [ "$run_event" = "push" ] && [ "$fast_forward_tree" -eq 1 ]; then
            return 0
        fi
        if [ "$run_event" = "pull_request" ] && [ -n "$run_id" ] && [ -n "$run_attempt" ]; then
            reserve_api_call || return 1
            # When main push needs full desktop_native (CI_POLICY_MODE='full' or
            # platform-sensitive diff), require all 3 full OS jobs plus Windows Exe.
            # When main push needs only neutral desktop_native (desktop-focus D45),
            # accept Linux full + Windows check (or full 3-OS) as proving main.
            # shellcheck disable=SC2016
            matched_jobs="$(EXPECTED_JOB="$expected_job" NEED_FULL_DESKTOP="$need_full_desktop" gh api --method GET \
                "repos/${GITHUB_REPOSITORY}/actions/runs/${run_id}/attempts/${run_attempt}/jobs" \
                -f per_page=100 \
                --jq '
                    ([.jobs[] | select(.conclusion == "success") | .name] | unique) as $ok |
                    ((($ok | index("Desktop Native (x86_64-unknown-linux-gnu)")) != null)
                        or ((($ok | index("Desktop Native Tests (x86_64-unknown-linux-gnu)")) != null)
                            and (($ok | index("Desktop Native Clippy & Fmt (x86_64-unknown-linux-gnu)")) != null))) as $linux_ok |
                    if (($ok | index(env.EXPECTED_JOB)) != null and ($ok | index("gates_ok")) != null) then
                        if $linux_ok then
                            if env.NEED_FULL_DESKTOP == "false" then
                                if (($ok | index("Desktop Native Check (x86_64-pc-windows-msvc)")) != null
                                    or ($ok | index("Desktop Native (x86_64-pc-windows-msvc)")) != null)
                                then 2 else 1 end
                            elif (($ok | index("Desktop Native (aarch64-apple-darwin)")) != null
                                and ($ok | index("Desktop Native (x86_64-pc-windows-msvc)")) != null
                                and ($ok | index("Desktop Native Windows Exe")) != null)
                            then 2 else 1 end
                        elif (($ok | index("Desktop Native Tests (x86_64-unknown-linux-gnu)")) != null
                            or ($ok | index("Desktop Native Clippy & Fmt (x86_64-unknown-linux-gnu)")) != null)
                        then 1
                        else 2 end
                    else 0 end
                ' 2>/dev/null)" || continue
            if [ "$matched_jobs" = 2 ]; then
                if [ "$fast_forward_tree" -eq 1 ]; then
                    if [ -n "$target_proof_file" ]; then
                        printf '%s %s %s\n' "$run_id" "$run_attempt" "$pr_head_sha" > "$target_proof_file"
                    fi
                    return 0
                fi
                # exact-head-receipt.mjs --verify-main-merge issues up to 4 API calls
                # (run, artifacts, receipt zip, attempt jobs). Reserve budget before invoking it.
                if [ $((api_calls + 4)) -gt "$MAX_API_CALLS" ]; then
                    return 1
                fi
                api_calls=$((api_calls + 4))
                if node "${SCRIPT_DIR}/exact-head-receipt.mjs" --verify-main-merge \
                    --repo "$GITHUB_REPOSITORY" \
                    --workflow "$workflow_file" \
                    --base-ref "$GITHUB_REF_NAME" \
                    --pr-head-sha "$pr_head_sha" \
                    --head-sha "$step_head" \
                    --head-tree-sha "$head_tree_sha" \
                    --run-id "$run_id" \
                    --run-attempt "$run_attempt" >/dev/null 2>&1; then
                    if [ -n "$target_proof_file" ]; then
                        printf '%s %s %s\n' "$run_id" "$run_attempt" "$pr_head_sha" > "$target_proof_file"
                    fi
                    return 0
                fi
            fi
        fi
    done <<< "$passing_runs"
    return 1
}

advance_proved_base() {
    local chain=()
    local commit=""
    while IFS= read -r commit; do
        [ -n "$commit" ] || continue
        chain+=("$commit")
    done < <(git rev-list --first-parent --reverse "${base_sha}..${head_sha}" 2>/dev/null || true)

    local count="${#chain[@]}"
    if [ "$count" -eq 0 ] || [ "$count" -gt "$MAX_CHAIN_COMMITS" ]; then
        return 1
    fi

    local step_proof_tmp=""
    step_proof_tmp="$(mktemp "${TMPDIR:-/tmp}/push-diff-step-proof.XXXXXX")"
    trap 'rm -f "$step_proof_tmp"' RETURN

    local prev="$base_sha"
    local i=0
    local step_head=""
    while [ "$i" -lt "$count" ]; do
        step_head="${chain[$i]}"
        rm -f "$step_proof_tmp"
        if ! merged_tree_passed "$prev" "$step_head" "$step_proof_tmp"; then
            base_sha="$prev"
            return 1
        fi
        if [ "$i" -eq $((count - 1)) ]; then
            if [ -n "$proof_file" ] && [ -f "$step_proof_tmp" ]; then
                cp "$step_proof_tmp" "$proof_file"
            fi
            base_sha="$head_sha"
            return 0
        fi
        if ! step_safe_for_prefix "$prev" "$step_head" "$step_proof_tmp"; then
            base_sha="$prev"
            return 1
        fi
        prev="$step_head"
        i=$((i + 1))
    done
    base_sha="$prev"
    return 1
}

if [ "$ancestor_only" -eq 0 ]; then
    if ! advance_proved_base && [ -n "$proof_file" ]; then
        rm -f "$proof_file"
    fi
fi

printf '%s\n' "$base_sha"
