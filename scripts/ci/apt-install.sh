#!/usr/bin/env bash
# Configures speed-ordered Ubuntu apt mirrors and optionally installs packages
# on a GitHub runner without letting a stalled mirror hold the job for its
# whole timeout budget.
#
# Usage:
#   scripts/ci/apt-install.sh --configure-only
#   scripts/ci/apt-install.sh --list-groups
#   scripts/ci/apt-install.sh --print-group-manifest <group>
#   scripts/ci/apt-install.sh [--cache-dir <dir>] [--package-group <group>] [--verify-closure-manifest <file>] [--playwright-chromium] [<package>...]
# Optional environment:
#   EVB_APT_SNAPSHOT_URL=https://snapshot.ubuntu.com/ubuntu/<timestamp>
set -euo pipefail

export NEEDRESTART_SUSPEND=1
export NEEDRESTART_MODE=l

# Canonical Ubuntu 26.04 package groups shared by setup-ci-env and ci-nightly.
# Format: "<group>:<space-separated apt-install.sh package or flag arguments>"
UBUNTU_PACKAGE_GROUPS=(
    'pdf:poppler-utils qpdf'
    'desktop-engine:djvulibre-bin poppler-utils qpdf libfontconfig1 libxkbcommon-x11-0 mesa-vulkan-drivers libvulkan1'
    'pdf-ffmpeg:poppler-utils qpdf ffmpeg'
    'pdf-imagemagick:poppler-utils qpdf imagemagick'
    'pdf-poppler:poppler-utils'
    'pdf-xdotool:poppler-utils qpdf xdotool'
    'chromium:--playwright-chromium'
    'chromium-pdf:--playwright-chromium poppler-utils qpdf'
    'chromium-djvu-print:--playwright-chromium djvulibre-bin poppler-utils qpdf'
)

list_package_groups() {
    local entry
    for entry in "${UBUNTU_PACKAGE_GROUPS[@]}"; do
        printf '%s\n' "${entry%%:*}"
    done
}

resolve_package_group() {
    local requested="$1" entry
    group_args=()
    for entry in "${UBUNTU_PACKAGE_GROUPS[@]}"; do
        if [ "${entry%%:*}" = "$requested" ]; then
            read -r -a group_args <<< "${entry#*:}"
            return 0
        fi
    done
    echo "Unknown Ubuntu package group: $requested" >&2
    exit 2
}

expand_package_arguments() {
    local arg package
    local -a chromium_packages=()
    local -a packages=()
    for arg in "$@"; do
        case "$arg" in
            --playwright-chromium)
                # Playwright 1.63.0 nativeDeps.ts, ubuntu26.04: tools + chromium.
                # Keep in step with Playwright's pinned Ubuntu 26.04 dependency set.
                chromium_packages=(
                    xvfb fonts-noto-color-emoji fonts-unifont libfontconfig1 libfreetype6
                    xfonts-cyrillic xfonts-scalable fonts-liberation fonts-ipafont-gothic
                    fonts-wqy-zenhei fonts-tlwg-loma-otf fonts-freefont-ttf
                    libasound2t64 libatk-bridge2.0-0t64 libatk1.0-0t64 libatspi2.0-0t64
                    libcairo2 libcups2t64 libdbus-1-3 libdrm2 libgbm1 libglib2.0-0t64
                    libnspr4 libnss3 libpango-1.0-0 libx11-6 libxcb1 libxcomposite1
                    libxdamage1 libxext6 libxfixes3 libxkbcommon0 libxrandr2
                )
                ;;
            *)
                packages+=("$arg")
                ;;
        esac
    done
    resolved_packages=(
        ${packages[@]+"${packages[@]}"}
        ${chromium_packages[@]+"${chromium_packages[@]}"}
    )
    for package in ${resolved_packages[@]+"${resolved_packages[@]}"}; do
        if [[ -z "$package" || "$package" == -* ]]; then
            echo "invalid package argument: $package" >&2
            exit 2
        fi
    done
}

as_root() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    else
        sudo "$@"
    fi
}

apt_etc_dir="${EVB_APT_ETC_DIR:-/etc/apt}"
snapshot_url=
normalize_snapshot_url() {
    snapshot_url=
    if [ -n "${EVB_APT_SNAPSHOT_URL:-}" ]; then
        if [[ ! "$EVB_APT_SNAPSHOT_URL" =~ ^https://[A-Za-z0-9._:/-]+$ ]]; then
            echo "Invalid EVB_APT_SNAPSHOT_URL (expected https://...): $EVB_APT_SNAPSHOT_URL" >&2
            exit 2
        fi
        snapshot_url="${EVB_APT_SNAPSHOT_URL%/}/"
    fi
}

rewrite_ubuntu_sources() {
    local source_pattern="$1" replacement_uri="$2" mirror_list="$3"
    local orig_dir="$apt_etc_dir/evb-sources-orig" source backup escaped_mirror_list
    escaped_mirror_list=$(printf '%s' "$mirror_list" | sed -E 's/[][(){}.^$*+?|\\#]/\\&/g')
    local -a source_files=("$apt_etc_dir/sources.list" "$apt_etc_dir/sources.list.d/ubuntu.sources")
    local had_nullglob=0
    if shopt -q nullglob; then
        had_nullglob=1
    else
        shopt -s nullglob
    fi
    source_files+=("$apt_etc_dir"/sources.list.d/ubuntu*.list)
    if [ "$had_nullglob" -eq 0 ]; then
        shopt -u nullglob
    fi
    as_root mkdir -p "$orig_dir"
    for source in "${source_files[@]}"; do
        if [ -f "$source" ]; then
            backup="$orig_dir/$(basename "$source")"
            if [ ! -f "$backup" ]; then
                as_root cp -p "$source" "$backup"
            fi
            sed -E "s#(https?://${source_pattern}/?|mirror\+file:${escaped_mirror_list})#${replacement_uri}#g" "$backup" | as_root tee "$source" >/dev/null
        fi
    done
}

# Mirrors in the order apt tries them; empty when a snapshot is used.
mirror_order=()
mirror_list="$apt_etc_dir/apt-mirrors.txt"

write_mirror_list() {
    local mirror priority=0
    for mirror in "${mirror_order[@]}"; do
        priority=$((priority + 1))
        printf '%s\tpriority:%s\n' "$mirror" "$priority"
    done | as_root tee "$mirror_list" >/dev/null
}

configure_apt_mirrors() {
    local probe_timeout_seconds=5
    local source_pattern arch codename outcomes index mirror outcome elapsed
    local -a candidates timed stalled

    normalize_snapshot_url

    arch=$(dpkg --print-architecture)
    case "$arch" in
        amd64)
            source_pattern='(azure\.)?(archive|security)\.ubuntu\.com/ubuntu'
            candidates=(
                http://archive.ubuntu.com/ubuntu/
                http://mirrors.edge.kernel.org/ubuntu/
                http://ubuntu.mirrors.ovh.net/ubuntu/
            )
            ;;
        *)
            source_pattern='(azure\.)?ports\.ubuntu\.com/ubuntu-ports'
            candidates=(
                http://ports.ubuntu.com/ubuntu-ports/
                http://mirrors.mit.edu/ubuntu-ports/
                http://ftp.fau.de/ubuntu-ports/
            )
            ;;
    esac

    if [ -n "$snapshot_url" ]; then
        echo "Using signed Ubuntu snapshot repository: ${snapshot_url}" >&2
        as_root mkdir -p "$apt_etc_dir/apt.conf.d"
        as_root tee "$apt_etc_dir/apt.conf.d/80evb-mirror-failover" >/dev/null <<'CONF'
Acquire::Retries "0";
Acquire::http::Timeout "15";
Acquire::https::Timeout "15";
Acquire::ForceIPv4 "true";
Acquire::Check-Valid-Until "false";
DPkg::Lock::Timeout "120";
CONF
        rewrite_ubuntu_sources "$source_pattern" "$snapshot_url" "$mirror_list"
        return 0
    fi

    codename=$(sed -n 's/^VERSION_CODENAME=//p' /etc/os-release 2>/dev/null || true)
    outcomes=$(mktemp -d)

    # Time a package index of about 2 MB: a mirror can answer first and still
    # load too slowly for `apt-get update` to finish.
    probe_mirror() {
        local candidate="$1" result_file="$2" started
        started=$(date +%s%N)
        if ! timeout $((probe_timeout_seconds + 3)) /usr/lib/apt/apt-helper download-file \
            "${candidate}dists/${codename}/main/binary-${arch}/Packages.gz" "$result_file.Packages.gz" \
            -o Acquire::http::Timeout="$probe_timeout_seconds" \
            -o Acquire::Retries=0 \
            -o Acquire::ForceIPv4=true >/dev/null 2>&1; then
            echo stalled > "$result_file"
            return
        fi
        echo $(( ($(date +%s%N) - started) / 1000000 )) > "$result_file"
    }

    index=0
    for mirror in "${candidates[@]}"; do
        probe_mirror "$mirror" "$outcomes/$index" &
        index=$((index + 1))
    done
    wait

    timed=()
    stalled=()
    index=0
    for mirror in "${candidates[@]}"; do
        outcome=$(cat "$outcomes/$index")
        if [ "$outcome" = stalled ]; then
            stalled+=("$mirror")
            echo "apt mirror $mirror did not finish the speed probe; keeping it as a fallback only" >&2
        else
            timed+=("$outcome $mirror")
        fi
        index=$((index + 1))
    done
    rm -rf "$outcomes"

    mirror_order=()
    if [ "${#timed[@]}" -gt 0 ]; then
        while read -r elapsed mirror; do
            mirror_order+=("$mirror")
            echo "apt mirror $mirror finished the speed probe in ${elapsed} ms" >&2
        done < <(printf '%s\n' "${timed[@]}" | sort -n)
    fi
    mirror_order+=("${stalled[@]}")

    write_mirror_list

    as_root mkdir -p "$apt_etc_dir/apt.conf.d"
    as_root tee "$apt_etc_dir/apt.conf.d/80evb-mirror-failover" >/dev/null <<'CONF'
Acquire::Retries "0";
Acquire::http::Timeout "15";
Acquire::https::Timeout "15";
Acquire::ForceIPv4 "true";
DPkg::Lock::Timeout "120";
CONF

    rewrite_ubuntu_sources "$source_pattern" "mirror+file:$mirror_list" "$mirror_list"
}

if [ "$#" -eq 1 ] && [ "$1" = "--configure-only" ]; then
    configure_apt_mirrors
    exit 0
fi

if [ "$#" -eq 1 ] && [ "$1" = "--list-groups" ]; then
    list_package_groups
    exit 0
fi

if [ "$#" -eq 2 ] && [ "$1" = "--print-group-manifest" ]; then
    resolve_package_group "$2"
    expand_package_arguments ${group_args[@]+"${group_args[@]}"}
    printf '%s\n' "${resolved_packages[@]}" | LC_ALL=C sort -u
    exit 0
fi

usage() {
    echo "usage: $0 [--configure-only | --list-groups | --print-group-manifest <group> | [--cache-dir <dir>] [--package-group <group>] [--verify-closure-manifest <file>] [--playwright-chromium] [<package>...]]" >&2
    exit 2
}

cache_dir=
package_group=
closure_manifest=
raw_args=()
while [ "$#" -gt 0 ]; do
    case "$1" in
        --cache-dir)
            if [ "$#" -lt 2 ] || [[ -z "$2" || "$2" == -* ]]; then
                usage
            fi
            cache_dir=$2
            shift 2
            ;;
        --package-group)
            if [ "$#" -lt 2 ] || [[ -z "$2" || "$2" == -* ]] || [ -n "$package_group" ]; then
                usage
            fi
            package_group=$2
            shift 2
            ;;
        --verify-closure-manifest)
            if [ "$#" -lt 2 ] || [[ -z "$2" || "$2" == -* ]] || [ -n "$closure_manifest" ]; then
                usage
            fi
            closure_manifest=$2
            shift 2
            ;;
        --playwright-chromium)
            raw_args+=("$1")
            shift
            ;;
        *)
            raw_args+=("$@")
            break
            ;;
    esac
done

if [ -n "$closure_manifest" ]; then
    if [ ! -f "$closure_manifest" ]; then
        echo "Closure manifest not found: $closure_manifest" >&2
        exit 2
    fi
    closure_manifest="$(cd -- "$(dirname -- "$closure_manifest")" && pwd -P)/$(basename -- "$closure_manifest")"
fi

if [ -n "$package_group" ]; then
    resolve_package_group "$package_group"
    raw_args=(
        ${group_args[@]+"${group_args[@]}"}
        ${raw_args[@]+"${raw_args[@]}"}
    )
fi

expand_package_arguments ${raw_args[@]+"${raw_args[@]}"}
set -- ${resolved_packages[@]+"${resolved_packages[@]}"}
[ "$#" -gt 0 ] || usage

ubuntu_source_parts=$(mktemp -d)
apt_hooks_conf=$(mktemp)
printf '#clear DPkg::Pre-Install-Pkgs;\n#clear DPkg::Post-Invoke;\n' > "$apt_hooks_conf"
chmod 644 "$apt_hooks_conf"
archive_dir=
trap 'rm -rf "$ubuntu_source_parts" "$apt_hooks_conf"; if [ -n "$archive_dir" ]; then as_root rm -rf -- "$archive_dir"; fi' EXIT

# Omit --no-upgrade when callers pass explicit package=version pins so apt
# can still satisfy requested versions of preinstalled runner packages.
no_upgrade_flags=(--no-upgrade)
for requested_pkg in "$@"; do
    if [[ "$requested_pkg" == *=* ]]; then
        no_upgrade_flags=()
        break
    fi
done

shopt -s nullglob
verify_cached_archives() (
    cd -- "$cache_dir" || exit
    export LC_ALL=C
    local -a filenames=(*.deb)
    # Check the exact member list as well as the bytes. Extra archives must
    # never become explicit apt install arguments.
    [ -f checksums.sha256 ] &&
        [ "$(cut -c 67- checksums.sha256)" = "$(printf '%s\n' "${filenames[@]}")" ] &&
        sha256sum -c checksums.sha256 >/dev/null
)

verify_closure_manifest() (
    local target_dir="$1" manifest_file="$2" filtered expected_files actual_files
    cd -- "$target_dir" || exit 1
    export LC_ALL=C
    local -a filenames=(*.deb)
    [ "${#filenames[@]}" -gt 0 ] || exit 1
    filtered=$(grep -Ev '^[[:space:]]*(#|$)' "$manifest_file" || true)
    [ -n "$filtered" ] || exit 1
    while IFS= read -r line; do
        if [[ ! "$line" =~ ^[0-9a-f]{64}[[:space:]][[:space:]][^/[:space:]]+\.deb$ ]]; then
            echo "Malformed closure manifest entry: $line" >&2
            exit 1
        fi
    done <<< "$filtered"
    expected_files=$(printf '%s\n' "$filtered" | cut -c 67- | sort)
    actual_files=$(printf '%s\n' "${filenames[@]}" | sort)
    [ "$expected_files" = "$actual_files" ] || exit 1
    printf '%s\n' "$filtered" | sha256sum -c - >/dev/null
)

normalize_snapshot_url

if [ -n "$cache_dir" ]; then
    mkdir -p -- "$cache_dir"
    cache_dir=$(cd -- "$cache_dir" && pwd -P)
    manifest=$(printf '%s\n' "$@" | LC_ALL=C sort -u)
    cached_snapshot_url=
    if [ -f "$cache_dir/snapshot-url.txt" ]; then
        cached_snapshot_url=$(cat "$cache_dir/snapshot-url.txt")
    fi
    archives=("$cache_dir"/*.deb)
    if [ "${#archives[@]}" -gt 0 ] && [ -f "$cache_dir/packages.txt" ] \
        && [ "$(cat "$cache_dir/packages.txt")" = "$manifest" ] \
        && [ "$cached_snapshot_url" = "$snapshot_url" ]; then
        if verify_cached_archives && { [ -z "$closure_manifest" ] || verify_closure_manifest "$cache_dir" "$closure_manifest"; }; then
            # Explicit local archives let apt resolve and order dependencies even
            # with empty lists. Disable every mirror source for this transaction.
            offline_sources="$ubuntu_source_parts/empty.list"
            : > "$offline_sources"
            if as_root env DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1 NEEDRESTART_MODE=l timeout 300 apt-get \
                -c "$apt_hooks_conf" \
                -o "Dir::Etc::sourcelist=$offline_sources" -o "Dir::Etc::sourceparts=$ubuntu_source_parts" \
                -o Dpkg::Options::=--force-unsafe-io \
                install -y --no-remove "${no_upgrade_flags[@]}" --no-install-recommends "$@" "${archives[@]}"; then
                exit 0
            fi
            rm -f -- "$offline_sources"
            echo 'Cached apt install failed; refreshing package archives from Ubuntu mirrors' >&2
        elif [ -n "$closure_manifest" ]; then
            echo 'Cached apt archives failed pinned closure verification; failing closed' >&2
            exit 1
        else
            echo 'Cached apt archives failed verification; refreshing from Ubuntu mirrors' >&2
        fi
    fi
    rm -f -- "$cache_dir/packages.txt" "$cache_dir/checksums.sha256" "$cache_dir/snapshot-url.txt" "$cache_dir"/*.deb
fi

configure_apt_mirrors

archive_dir=$(mktemp -d)
# Allow apt's unprivileged download user to traverse the archive directory.
chmod 755 "$archive_dir"
apt_opts=(-o "Dir::Cache::archives=$archive_dir" -o "Dir::Cache::archives::partial=$archive_dir/partial")

# Only the Ubuntu archive serves the packages this script installs. The runner
# image also lists dl.google.com and packages.microsoft.com, whose indexes fail
# `apt-get update` with "Hash Sum mismatch" while they are mid-publish, so
# update and install from a source directory that holds the Ubuntu entries alone.
for source in "$apt_etc_dir"/sources.list.d/*; do
    case "$(basename "$source")" in
        ubuntu.sources|ubuntu*.list)
            as_root cp "$source" "$ubuntu_source_parts"/
            ;;
    esac
done
if [ -n "$(ls -A "$ubuntu_source_parts")" ]; then
    apt_opts+=(-o "Dir::Etc::sourceparts=$ubuntu_source_parts")
fi

clean_retry_archives() {
    # Retain completed, apt-verified .deb archives across retries within this
    # isolated invocation, while clearing interrupted partial transfers and any
    # archive superseded by a refreshed apt-get update index.
    local -a partial_files=("$archive_dir"/partial/*)
    if [ "${#partial_files[@]}" -gt 0 ]; then
        as_root rm -rf -- "${partial_files[@]}" || return
    fi
    local -a retained=("$archive_dir"/*.deb)
    if [ "${#retained[@]}" -gt 0 ]; then
        as_root env DEBIAN_FRONTEND=noninteractive timeout 60 apt-get "${apt_opts[@]}" autoclean >/dev/null || return
    fi
}

install_packages() {
    local -a downloaded
    clean_retry_archives || return
    if [ -z "$cache_dir" ] && [ -z "$closure_manifest" ]; then
        as_root env DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1 NEEDRESTART_MODE=l timeout 300 apt-get "${apt_opts[@]}" \
            -c "$apt_hooks_conf" -o Dpkg::Options::=--force-unsafe-io \
            install -y "${no_upgrade_flags[@]}" --no-install-recommends "$@"
        return
    fi

    as_root env DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1 NEEDRESTART_MODE=l timeout 300 apt-get "${apt_opts[@]}" \
        install -y --download-only "${no_upgrade_flags[@]}" --no-install-recommends "$@" || return
    if [ -n "$closure_manifest" ]; then
        if ! verify_closure_manifest "$archive_dir" "$closure_manifest"; then
            echo 'Downloaded apt archives failed pinned closure verification; failing closed' >&2
            exit 1
        fi
    fi
    if [ -n "$cache_dir" ]; then
        downloaded=("$archive_dir"/*.deb)
        rm -f -- "$cache_dir"/*.deb "$cache_dir/checksums.sha256" "$cache_dir/packages.txt" "$cache_dir/snapshot-url.txt" || return
        if [ "${#downloaded[@]}" -gt 0 ]; then
            cp -- "${downloaded[@]}" "$cache_dir/" || return
            (cd -- "$cache_dir" && export LC_ALL=C && sha256sum -- *.deb > checksums.sha256) || return
        fi
    fi
    as_root env DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1 NEEDRESTART_MODE=l timeout 300 apt-get "${apt_opts[@]}" \
        -c "$apt_hooks_conf" -o Dpkg::Options::=--force-unsafe-io \
        install -y --no-download "${no_upgrade_flags[@]}" --no-install-recommends "$@" || return
    if [ -n "$cache_dir" ]; then
        printf '%s\n' "$manifest" > "$cache_dir/packages.txt"
        if [ -n "$snapshot_url" ]; then
            printf '%s\n' "$snapshot_url" > "$cache_dir/snapshot-url.txt"
        else
            rm -f -- "$cache_dir/snapshot-url.txt"
        fi
    fi
}

for attempt in 1 2; do
    if as_root timeout 90 apt-get "${apt_opts[@]}" update && install_packages "$@"; then
        exit 0
    fi
    if [ "$attempt" -lt 2 ]; then
        echo "apt install attempt ${attempt} failed; retrying" >&2
        if [ "${#mirror_order[@]}" -gt 1 ]; then
            # The probe can misjudge a mirror, so start the retry on the next one.
            mirror_order=("${mirror_order[@]:1}" "${mirror_order[0]}")
            write_mirror_list
        fi
        sleep $((attempt * 15))
    fi
done

echo "apt install failed after 2 attempts: $*" >&2
exit 1
