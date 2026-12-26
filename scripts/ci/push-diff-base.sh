#!/usr/bin/env bash
# Prints the commit a push run should diff from.
#
# Skipping a lane claims the base already proved it, so the base has to be
# a commit whose push run actually succeeded. A cancelled, unfinished, or
# failed run proves nothing, and diffing from a failed run lets a red lane
# stay skipped on every later commit that does not touch its paths, which
# turns a broken tree into a green `gates_ok`. Starting at the push event's
# `before` commit, intersect its whole first-parent history with the newest 100
# successful push runs of this workflow on the current branch in one API query.
# The distance has no limit: on a busy day dozens of merges land between two
# green runs, and the far green commit is still the right base. When there is no
# such commit (or for a new ref with an empty or all-zero `before`), emit
# `unavailable-push-base` so the classifier fails open and selects every job.
#
# Pull requests prove nothing here: their gate leaves the slow lanes to main, so
# the push run repeats every lane for the whole range since the green ancestor.
# That also covers commits whose own queued run was replaced by a newer one.
#
# Usage: push-diff-base.sh <before-sha> <head-sha> [workflow-file]
set -euo pipefail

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

ancestors="$(git rev-list --first-parent "$before_sha" 2>/dev/null || true)"
if [ -z "$ancestors" ]; then
    printf '%s\n' 'unavailable-push-base'
    exit 0
fi

# `electron` starts from a commit that a push run on main proved, so those runs
# count for it too. It has none of its own until its first green one.
branches=("$GITHUB_REF_NAME")
if [ "$GITHUB_REF_NAME" = electron ]; then
    branches+=(main)
fi

passing_push_shas=""
for branch in "${branches[@]}"; do
    passing_push_shas+="$(gh api --method GET \
        "repos/${GITHUB_REPOSITORY}/actions/workflows/${workflow_file}/runs" \
        -f event=push \
        -f branch="$branch" \
        -f status=success \
        -f per_page=100 \
        --jq '.workflow_runs[] | select(.status == "completed" and .conclusion == "success") | .head_sha' 2>/dev/null)"$'\n' || {
        # The API is unreachable, so no base can be trusted to have proved anything.
        printf '%s\n' 'unavailable-push-base'
        exit 0
    }
done

# Newest first, as `git rev-list` prints them.
green_ancestors="$(printf '%s\n' "$ancestors" | grep -Fx -f <(printf '%s\n' "$passing_push_shas") || true)"

base_sha=""
while IFS= read -r candidate; do
    [ -n "$candidate" ] || continue
    if git merge-base --is-ancestor "$candidate" "$head_sha" 2>/dev/null; then
        base_sha="$candidate"
        break
    fi
done <<< "$green_ancestors"

if [ -z "$base_sha" ]; then
    printf '%s\n' 'unavailable-push-base'
    exit 0
fi

printf '%s\n' "$base_sha"
