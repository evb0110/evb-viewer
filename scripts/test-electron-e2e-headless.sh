#!/bin/bash
set -euo pipefail

script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd -- "$script_dir/.." && pwd)"
progress_reporter="$repo_root/vitest.shared.config.ts"

current_phase="initializing"
phase_started_at=$SECONDS
child_pid=""

set_phase() {
  current_phase="$1"
  phase_started_at=$SECONDS
  printf '[%s] [phase] %s\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')" "$current_phase"
}

on_signal() {
  local signal="$1"
  local elapsed=$((SECONDS - phase_started_at))
  printf '[%s] [signal %s] active phase: %s (%ss)\n' "$(date -u '+%Y-%m-%dT%H:%M:%SZ')" "$signal" "$current_phase" "$elapsed"
  if [ -n "$child_pid" ]; then
    set_phase "teardown"
    # Signal the child's own process group (started under `set -m`) so Vitest
    # and its workers receive cancellation directly and exit before returning.
    kill -s "$signal" -- -"$child_pid" 2>/dev/null || kill -s "$signal" "$child_pid" 2>/dev/null || true
    wait "$child_pid" 2>/dev/null || true
  fi
  if [ "$signal" = "SIGINT" ]; then
    exit 130
  fi
  exit 143
}

trap 'on_signal SIGINT' INT
trap 'on_signal SIGTERM' TERM

platform="$(uname -s)"
case "$platform" in
  Darwin) node_platform="darwin" ;;
  Linux) node_platform="linux" ;;
  *) node_platform="$(printf '%s' "$platform" | tr '[:upper:]' '[:lower:]')" ;;
esac

IFS=$'\t' read -r no_focus hide_window hidden_app_bundle host_display_isolation < <(
  node --import tsx scripts/electron-run/printElectronE2EHeadlessRunnerConfig.ts "$node_platform"
)

if [ "${1:-}" = "--no-build" ]; then
  target_project="${2:-}"
  if [ -z "$target_project" ]; then
    echo "--no-build requires a Vitest project name." >&2
    exit 1
  fi
  if [ "$target_project" = "e2e-visible-window" ]; then
    echo "The visible-window project cannot run through the headless runner." >&2
    exit 1
  fi
  shift 2
  test_command=(node "$repo_root/node_modules/vitest/vitest.mjs" run --project "$target_project")
  if [ "${1:-}" = "--lane-shard" ]; then
    shard_arguments="$(node scripts/electron-e2e-lanes.mjs --lane-shard "$target_project" "${2:-}")"
    shift 2
    while IFS= read -r argument; do
      test_command+=("$argument")
    done <<< "$shard_arguments"
  fi
  has_reporter_flag=0
  has_progress_reporter=0
  for arg in "$@"; do
    case "$arg" in
      --reporter)
        has_reporter_flag=1
        ;;
      --reporter=*)
        has_reporter_flag=1
        if [[ "$arg" == *vitest.shared.config.ts ]]; then
          has_progress_reporter=1
        fi
        ;;
      *vitest.shared.config.ts)
        has_progress_reporter=1
        ;;
    esac
  done
  test_command+=("$@")
  if [ "$has_reporter_flag" -eq 0 ]; then
    test_command+=(--reporter=default)
  fi
  if [ "$has_progress_reporter" -eq 0 ]; then
    test_command+=(--reporter="$progress_reporter")
  fi
else
  echo "Usage: $0 --no-build <vitest-project> [--lane-shard <1|2>] [Vitest arguments...]" >&2
  exit 1
fi


case "$node_platform:$(locale charmap 2>/dev/null || true)" in
  # Chromium encodes dropped and native file paths through the locale, so a
  # non-UTF-8 inherited locale (LANG=C on a service host) mangles non-Latin names.
  linux:UTF-8) ;;
  linux:*) export LANG=C.UTF-8 LC_ALL=C.UTF-8 ;;
esac

# Parallel files per lane on Linux, where each Vitest worker starts a private
# Xvfb display; elsewhere concurrent apps share one desktop. On low-memory
# containers/machines (<= 7 GiB), keep the default at 1 unless overridden.
default_max_workers=1
if [ "$host_display_isolation" = "xvfb" ]; then
  default_max_workers="$(node --input-type=module -e 'import { pathToFileURL } from "node:url"; const mod = await import(pathToFileURL(process.argv[1]).href); process.stdout.write(String(mod.resolveHostResourceBudget().electronE2EMaxWorkers));' "${repo_root}/scripts/lib/host-resource-budget.mjs" 2>/dev/null || echo 2)"
fi
max_workers="${EVB_E2E_MAX_WORKERS:-$default_max_workers}"
case "$max_workers" in
  ''|*[!0-9]*|0)
    echo "EVB_E2E_MAX_WORKERS must be a positive integer, got '$max_workers'." >&2
    exit 1
    ;;
esac
export EVB_E2E_MAX_WORKERS="$max_workers"

export EVB_AUTOMATION_DISABLE_SANDBOX=1
export EVB_AUTOMATION_NO_FOCUS="$no_focus"
export EVB_AUTOMATION_HIDE_WINDOW="$hide_window"
export EVB_AUTOMATION_USE_HIDDEN_APP_BUNDLE="$hidden_app_bundle"

launch_command=("${test_command[@]}")
if [ "$host_display_isolation" = "xvfb" ]; then
  set_phase "xvfb setup"
  # xvfb-run sets DISPLAY only. A shell from a Wayland desktop also exports
  # WAYLAND_DISPLAY, and Chromium's Ozone layer then picks the desktop
  # compositor over the private X server.
  unset WAYLAND_DISPLAY
  export XDG_SESSION_TYPE=x11
  # Fit the canonical 900x672 content window at native scale 2, including
  # its frame. A 1200-pixel screen clips its height at that scale.
  export EVB_XVFB_SCREEN="${EVB_XVFB_SCREEN:-1920x1440x24}"
  if [ "$max_workers" -gt 1 ] || [ "${EVB_E2E_PER_WORKER_XVFB:-0}" = "1" ]; then
    if ! command -v Xvfb >/dev/null 2>&1; then
      echo "Xvfb is required for headless Linux Electron E2E. Run bash scripts/setup-linux-dev-host.sh." >&2
      exit 1
    fi
    # One X server per Vitest worker (tests/e2e/electron/helpers/workerXvfbSetup.ts),
    # so parallel files or concurrent burn-in passes never share a display,
    # clipboard, focus or xdotool window search.
    export EVB_E2E_PER_WORKER_XVFB=1
  else
    if ! command -v xvfb-run >/dev/null 2>&1; then
      echo "xvfb-run is required for headless Linux Electron E2E. Run bash scripts/setup-linux-dev-host.sh." >&2
      exit 1
    fi
    launch_command=(xvfb-run -a -s "-screen 0 $EVB_XVFB_SCREEN" "${test_command[@]}")
  fi
fi

set_phase "running Vitest ($target_project)"
exit_code=0
set -m
"${launch_command[@]}" &
child_pid=$!
set +m
wait "$child_pid" || exit_code=$?
child_pid=""
set_phase "teardown"
exit "$exit_code"
