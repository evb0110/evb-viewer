#!/usr/bin/env bash
# Configures speed-ordered Ubuntu apt mirrors and optionally installs packages
# on a GitHub runner without letting a stalled mirror hold the job for its
# whole timeout budget.
#
# Usage:
#   scripts/ci/apt-install.sh --configure-only
#   scripts/ci/apt-install.sh [--cache-dir <dir>] [--playwright-chromium] <package>...
set -euo pipefail

as_root() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    else
        sudo "$@"
    fi
}

configure_apt_mirrors() {
    local mirror_list=/etc/apt/apt-mirrors.txt
    local probe_timeout_seconds=5
    local source_pattern codename outcomes index mirror outcome elapsed priority source
    local -a candidates timed stalled ordered

    case "$(dpkg --print-architecture)" in
        amd64)
            source_pattern='(azure\.)?(archive|security)\.ubuntu\.com/ubuntu'
            candidates=(
                http://archive.ubuntu.com/ubuntu/
                http://mirrors.edge.kernel.org/ubuntu/
                http://mirrors.mit.edu/ubuntu/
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

    codename=$(sed -n 's/^VERSION_CODENAME=//p' /etc/os-release)
    outcomes=$(mktemp -d)

    probe_mirror() {
        local candidate="$1" result_file="$2" started
        started=$(date +%s%N)
        if ! timeout $((probe_timeout_seconds + 3)) /usr/lib/apt/apt-helper download-file \
            "${candidate}dists/${codename}/InRelease" "$result_file.InRelease" \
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
            echo "apt mirror $mirror is not answering; keeping it as a fallback only" >&2
        else
            timed+=("$outcome $mirror")
        fi
        index=$((index + 1))
    done
    rm -rf "$outcomes"

    ordered=()
    if [ "${#timed[@]}" -gt 0 ]; then
        while read -r elapsed mirror; do
            ordered+=("$mirror")
            echo "apt mirror $mirror answered probe in ${elapsed} ms" >&2
        done < <(printf '%s\n' "${timed[@]}" | sort -n)
    fi
    ordered+=("${stalled[@]}")

    priority=0
    for mirror in "${ordered[@]}"; do
        priority=$((priority + 1))
        printf '%s\tpriority:%s\n' "$mirror" "$priority"
    done | as_root tee "$mirror_list" >/dev/null

    as_root tee /etc/apt/apt.conf.d/80evb-mirror-failover >/dev/null <<'CONF'
Acquire::Retries "0";
Acquire::http::Timeout "15";
Acquire::https::Timeout "15";
Acquire::ForceIPv4 "true";
DPkg::Lock::Timeout "120";
CONF

    for source in /etc/apt/sources.list /etc/apt/sources.list.d/ubuntu.sources; do
        if [ -f "$source" ]; then
            as_root sed -i -E "s#https?://${source_pattern}/?#mirror+file:$mirror_list#g" "$source"
        fi
    done
}

if [ "$#" -eq 1 ] && [ "$1" = "--configure-only" ]; then
    configure_apt_mirrors
    exit 0
fi

usage() {
    echo "usage: $0 [--configure-only | [--cache-dir <dir>] [--playwright-chromium] <package>...]" >&2
    exit 2
}

cache_dir=
chromium_packages=()
while [ "$#" -gt 0 ]; do
    case "$1" in
        --cache-dir)
            if [ "$#" -lt 2 ] || [[ -z "$2" || "$2" == -* ]]; then
                usage
            fi
            cache_dir=$2
            shift 2
            ;;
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
            shift
            ;;
        *) break ;;
    esac
done

set -- "$@" "${chromium_packages[@]}"
[ "$#" -gt 0 ] || usage

for package in "$@"; do
    if [[ -z "$package" || "$package" == -* ]]; then
        echo "invalid package argument: $package" >&2
        exit 2
    fi
done

ubuntu_source_parts=$(mktemp -d)
archive_dir=
trap 'rm -rf "$ubuntu_source_parts"; if [ -n "$archive_dir" ]; then as_root rm -rf -- "$archive_dir"; fi' EXIT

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

if [ -n "$cache_dir" ]; then
    mkdir -p -- "$cache_dir"
    cache_dir=$(cd -- "$cache_dir" && pwd -P)
    manifest=$(printf '%s\n' "$@" | LC_ALL=C sort -u)
    archives=("$cache_dir"/*.deb)
    if [ "${#archives[@]}" -gt 0 ] && [ -f "$cache_dir/packages.txt" ] \
        && [ "$(cat "$cache_dir/packages.txt")" = "$manifest" ]; then
        if verify_cached_archives; then
            # Explicit local archives let apt resolve and order dependencies even
            # with empty lists. Disable every mirror source for this transaction.
            offline_sources="$ubuntu_source_parts/empty.list"
            : > "$offline_sources"
            if as_root env DEBIAN_FRONTEND=noninteractive timeout 300 apt-get \
                -o "Dir::Etc::sourcelist=$offline_sources" -o "Dir::Etc::sourceparts=$ubuntu_source_parts" \
                install -y --no-remove --no-install-recommends "$@" "${archives[@]}"; then
                exit 0
            fi
            rm -f -- "$offline_sources"
            echo 'Cached apt install failed; refreshing package archives from Ubuntu mirrors' >&2
        else
            echo 'Cached apt archives failed verification; refreshing from Ubuntu mirrors' >&2
        fi
    fi
    rm -f -- "$cache_dir/packages.txt" "$cache_dir/checksums.sha256" "${archives[@]}"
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
for source in /etc/apt/sources.list.d/*; do
    case "$(basename "$source")" in
        ubuntu.sources|ubuntu*.list)
            as_root cp "$source" "$ubuntu_source_parts"/
            ;;
    esac
done
if [ -n "$(ls -A "$ubuntu_source_parts")" ]; then
    apt_opts+=(-o "Dir::Etc::sourceparts=$ubuntu_source_parts")
fi

install_packages() {
    local -a downloaded
    if [ -z "$cache_dir" ]; then
        as_root env DEBIAN_FRONTEND=noninteractive timeout 300 apt-get "${apt_opts[@]}" install -y --no-install-recommends "$@"
        return
    fi

    rm -f -- "$archive_dir"/*.deb &&
        as_root env DEBIAN_FRONTEND=noninteractive timeout 300 apt-get "${apt_opts[@]}" \
            install -y --download-only --no-install-recommends "$@" || return
    downloaded=("$archive_dir"/*.deb)
    rm -f -- "$cache_dir"/*.deb || return
    if [ "${#downloaded[@]}" -gt 0 ]; then
        cp -- "${downloaded[@]}" "$cache_dir/" || return
        (cd -- "$cache_dir" && export LC_ALL=C && sha256sum -- *.deb > checksums.sha256) || return
    fi
    as_root env DEBIAN_FRONTEND=noninteractive timeout 300 apt-get "${apt_opts[@]}" \
        install -y --no-download --no-install-recommends "$@" || return
    printf '%s\n' "$manifest" > "$cache_dir/packages.txt"
}

for attempt in 1 2; do
    if as_root timeout 90 apt-get "${apt_opts[@]}" update && install_packages "$@"; then
        exit 0
    fi
    if [ "$attempt" -lt 2 ]; then
        echo "apt install attempt ${attempt} failed; retrying" >&2
        sleep $((attempt * 15))
    fi
done

echo "apt install failed after 2 attempts: $*" >&2
exit 1
