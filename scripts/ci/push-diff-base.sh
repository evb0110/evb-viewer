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
# as that head, and that pull request merged into the current branch with a
# passing run of the workflow on that head, the run covered the applicable PR
# gates for the changes since the proved base. The script prints the head itself so
# the classifier reuses the applicable PR gates, keeps policy and `build_wasm`
# for publication and the main WASM cache, and reruns any applicable Rust job
# at full scope. An in-flight `before` run is never accepted as proved.
#
# GitHub clears `.pull_requests` to `[]` on `pull_request` workflow runs after
# a pull request merges and its branch is deleted, so the target branch binding
# is verified through `commits/<sha>/pulls` instead of `.pull_requests[]`, and
# a `pull_request` run must show successful `Changed Area Detection
# (base:<branch>)` and `gates_ok` jobs in the same run. This excludes runs
# against a different base branch and runs that only passed `draft_gates`.
#
# Usage: push-diff-base.sh [--ancestor-only] <before-sha> <head-sha> [workflow-file]
set -euo pipefail

ancestor_only=0
if [ "${1:-}" = "--ancestor-only" ]; then
    ancestor_only=1
    shift
fi

before_sha="$1"
head_sha="$2"
workflow_file="${3:-ci.yml}"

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

merged_tree_passed() {
    local pr_head_sha head_tree_sha fast_forward_tree matched_pr passing_runs run_event run_id run_attempt expected_job matched_jobs
    [ "$(git rev-parse --verify --quiet "${head_sha}^1" 2>/dev/null || true)" = "$before_sha" ] || return 1
    pr_head_sha="$(git rev-parse --verify --quiet "${head_sha}^2" 2>/dev/null)" || return 1
    head_tree_sha="$(git rev-parse "${head_sha}^{tree}" 2>/dev/null)" || return 1

    fast_forward_tree=0
    if [ "$head_tree_sha" = "$(git rev-parse "${pr_head_sha}^{tree}" 2>/dev/null || true)" ] \
        && git merge-base --is-ancestor "$before_sha" "$pr_head_sha" 2>/dev/null; then
        fast_forward_tree=1
    fi

    matched_pr="$(HEAD_SHA="$head_sha" PR_HEAD_SHA="$pr_head_sha" gh api --method GET \
        "repos/${GITHUB_REPOSITORY}/commits/${head_sha}/pulls" \
        -f per_page=20 \
        --jq '[.[] | select(.merged_at != null and .merge_commit_sha == env.HEAD_SHA and .head.sha == env.PR_HEAD_SHA and .base.ref == env.GITHUB_REF_NAME)] | length' 2>/dev/null)" || return 1
    if [ "${matched_pr:-0}" -eq 0 ]; then
        matched_pr="$(HEAD_SHA="$head_sha" PR_HEAD_SHA="$pr_head_sha" gh api --method GET \
            "repos/${GITHUB_REPOSITORY}/commits/${pr_head_sha}/pulls" \
            -f per_page=20 \
            --jq '[.[] | select(.merged_at != null and .merge_commit_sha == env.HEAD_SHA and .head.sha == env.PR_HEAD_SHA and .base.ref == env.GITHUB_REF_NAME)] | length' 2>/dev/null)" || return 1
    fi
    [ "${matched_pr:-0}" -gt 0 ] || return 1

    passing_runs="$(gh api --method GET \
        "repos/${GITHUB_REPOSITORY}/actions/workflows/${workflow_file}/runs" \
        -f head_sha="$pr_head_sha" \
        -f per_page=20 \
        --jq '.workflow_runs[] | select(.status == "completed" and .conclusion == "success" and ((.event == "push") or (.event == "pull_request" and .head_repository.id != null and .head_repository.id == .repository.id))) | "\(.event) \(.id) \(.run_attempt // 1)"' 2>/dev/null)" || return 1
    expected_job="Changed Area Detection (base:${GITHUB_REF_NAME})"
    while IFS=' ' read -r run_event run_id run_attempt; do
        [ -n "$run_event" ] || continue
        if [ "$run_event" = "push" ] && [ "$fast_forward_tree" -eq 1 ]; then
            return 0
        fi
        if [ "$run_event" = "pull_request" ] && [ -n "$run_id" ] && [ -n "$run_attempt" ]; then
            matched_jobs="$(EXPECTED_JOB="$expected_job" gh api --method GET \
                "repos/${GITHUB_REPOSITORY}/actions/runs/${run_id}/attempts/${run_attempt}/jobs" \
                -f per_page=100 \
                --jq '[.jobs[] | select(.conclusion == "success" and (.name == env.EXPECTED_JOB or .name == "gates_ok")) | .name] | unique | length' 2>/dev/null)" || continue
            if [ "$matched_jobs" = 2 ]; then
                if [ "$fast_forward_tree" -eq 1 ]; then
                    return 0
                fi
                if node "${SCRIPT_DIR}/exact-head-receipt.mjs" --verify-main-merge \
                    --repo "$GITHUB_REPOSITORY" \
                    --workflow "$workflow_file" \
                    --base-ref "$GITHUB_REF_NAME" \
                    --pr-head-sha "$pr_head_sha" \
                    --head-sha "$head_sha" \
                    --head-tree-sha "$head_tree_sha" \
                    --run-id "$run_id" \
                    --run-attempt "$run_attempt" >/dev/null 2>&1; then
                    return 0
                fi
            fi
        fi
    done <<< "$passing_runs"
    return 1
}

if [ "$ancestor_only" -eq 0 ] && [ "$base_sha" = "$before_sha" ] && merged_tree_passed; then
    base_sha="$head_sha"
fi

printf '%s\n' "$base_sha"
