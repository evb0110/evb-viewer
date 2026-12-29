#!/usr/bin/env node

import { spawnSync } from 'node:child_process';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { CI_POLICY_MODE } from './lanes.ts';

export const CANONICAL_REPOSITORY = 'evb0110/evb-viewer';
export const MAIN_REF = 'refs/heads/main';

// Strictly anchored main caches pruned on refs/heads/main so the 10 GB repo
// cache quota never LRU-evicts active desktop, native Rust, or release caches.
// Intentionally excludes lookup-only / fail-on-cache-miss keys (`wasm-v6-*`,
// `wasm-simd-oracle-v1-*`) and multi-variant tool caches (`apt-debs-v2-*`,
// `toolchain-v1-Linux-X64-*`, etc.) so active PRs never suffer mid-run cache misses.
const ANCHORED_MAIN_RUST_CACHE_PATTERNS = Object.freeze([
    /^desktop-cargo-v2-(?<desktopCargo>(?:desktop-test|desktop-clippy|desktop-check|desktop-debug|desktop-win-release)-(?:x86_64-unknown-linux-gnu-Linux-X64|aarch64-apple-darwin-macOS-ARM64|x86_64-pc-windows-msvc-Windows-X64))-[0-9a-f]{8}-[0-9a-f]{8}-[0-9a-f]{8}$/iu,
    /^desktop-cargo-registry-v1-(?<desktopRegistry>[0-9a-f]{8})$/iu,
    /^v0-rust-(?<shard>native-test-fast-v3|native-ci-linux-x64|scan-cleanup-catastrophe-v2)-Linux-x64-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^v0-rust-(?<shard>android-ndk-v1)-ndk-[0-9a-f]{12}-Linux-x64-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^v0-rust-(?<winShard>windows-native-ci-v2)-Windows_NT-x64-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^v0-rust-(?<armShard>arm64-native-test-fast)-Linux-arm64-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^v0-rust-(?<releaseDeps>release-deps-v1-release-(?:aarch64-apple-darwin(?:-engine)?-Darwin-arm64|x86_64-pc-windows-msvc-Windows_NT-x64|aarch64-pc-windows-msvc-Windows_NT-arm64|x86_64-unknown-linux-gnu-Linux-x64|aarch64-unknown-linux-gnu-Linux-arm64))-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^v3-rust-wasm-[0-9a-f]+-Linux-x64-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^v3-rust-wasm-pr-[0-9a-f]+-Linux-x64-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^(?<rolling>vitest-modules-unit-app-v1|vitest-modules-unit-v1|lint-caches-v2|typecheck-v2|electron-native-v3-ubuntu-26\.04-Linux-X64|windows-job-launcher-Windows-X64)-.+$/u,
]);

// Retired cache families whose jobs moved to newer keys or Linux-only CI stores.
// Deleted unconditionally on main to reclaim quota immediately.
const RETIRED_MAIN_CACHE_PATTERNS = Object.freeze([
    /^desktop-cargo-v1-.+$/u,
    /^desktop-cargo-v2-desktop-debug-x86_64-pc-windows-msvc-.+$/iu,
    /^desktop-cargo-registry-v1-(?:Linux-X64|macOS-ARM64|Windows-X64)-.+$/iu,
    /^v0-rust-desktop-native-(?:debug-v2|win-release-v2)-(?:x86_64-unknown-linux-gnu-Linux-x64|aarch64-apple-darwin-Darwin-arm64|x86_64-pc-windows-msvc-Windows_NT-x64)-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^v0-rust-desktop-native-(?:x86_64-unknown-linux-gnu-Linux-x64|aarch64-apple-darwin-Darwin-arm64|x86_64-pc-windows-msvc-Windows_NT-x64|aarch64-unknown-linux-gnu-Linux-arm64|aarch64-pc-windows-msvc-Windows_NT-arm64)-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^apt-desktop-v1-.+$/u,
    /^v0-rust-(?:other|pdf-page-ops|scan-cleanup|native-test-fast|native-test-fast-v2|scan-cleanup-catastrophe)-Linux-x64-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^v0-rust-windows-native-ci-Windows_NT-x64-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^v0-rust-(?:arm64-other|arm64-scan-cleanup)-Linux-arm64-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^v2-rust-wasm(?:-pr)?-[0-9a-f]+-Linux-x64-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^v3-rust-wasm(?:-pr)?-[0-9a-f]+-(?:Darwin-arm64|Windows_NT-x64|Windows_NT-arm64|Linux-arm64)-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^electron-native-v2-.+$/u,
    // Non-Linux pnpm stores, Electron archives, and toolchains ate ~1.0 GiB of
    // the 10 GB repo quota even though only Linux x64 runs push JS/Electron CI.
    /^pnpm-store-v2-(?:Linux-arm64|macOS-arm64|Windows-x64|Windows-arm64)-.+$/u,
    /^electron-bin-v2-(?:macOS-ARM64|Windows-X64)-.+$/u,
    /^toolchain-v1-(?:Linux-ARM64|macOS-ARM64|Windows-X64|Windows-ARM64)-.+$/u,
]);

// Daily/non-desktop intermediate caches paused ONLY while `CI_POLICY_MODE` in
// `scripts/ci/lanes.ts` is `'desktop-focus'` so all active desktop families,
// both Nightly `release-deps-v1` caches, AND the two timeout-sensitive daily
// caches (`v0-rust-android-ndk-v1`, `v0-rust-windows-native-ci-v2`) keep
// > 1.75 GiB headroom under 10 GiB while every paused job stays < 60% of its
// `timeout-minutes` when cold. Flipping `CI_POLICY_MODE` back to `'full'`
// restores all paused caches automatically in one line.
const DESKTOP_FOCUS_PAUSED_MAIN_CACHE_PATTERNS = Object.freeze([
    /^v3-rust-wasm-[0-9a-f]+-Linux-x64-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^v3-rust-wasm-pr-[0-9a-f]+-Linux-x64-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^wasm-pr-v1-Linux-.+$/u,
    /^wasm-simd-oracle-pr-v1-Linux-.+$/u,
    /^gradle-v1-Linux-X64-.+$/u,
    /^v0-rust-native-ci-linux-x64-Linux-x64-[0-9a-f]{8}-[0-9a-f]{8}$/u,
    /^v0-rust-scan-cleanup-catastrophe-v2-Linux-x64-[0-9a-f]{8}-[0-9a-f]{8}$/u,
]);

/**
 * Classifies a cache key into a stable logical family for superseded-entry
 * pruning, or returns `null` if the key is not an anchored main cache.
 *
 * @param {string} key
 * @param {{ policyMode?: 'desktop-focus' | 'full' }} [options]
 * @returns {string | null}
 */
export function classifyMainRustCacheFamily(key, { policyMode = CI_POLICY_MODE } = {}) {
    if (RETIRED_MAIN_CACHE_PATTERNS.some((pattern) => pattern.test(key))) {
        return `retired:${key}`;
    }
    if (policyMode === 'desktop-focus' && DESKTOP_FOCUS_PAUSED_MAIN_CACHE_PATTERNS.some((pattern) => pattern.test(key))) {
        return `retired:desktop-focus:${key}`;
    }
    for (const pattern of ANCHORED_MAIN_RUST_CACHE_PATTERNS) {
        const match = pattern.exec(key);
        if (!match) {
            continue;
        }
        if (match.groups?.desktopCargo) {
            return `desktop-cargo-v2:${match.groups.desktopCargo.toLowerCase()}`;
        }
        if (match.groups?.desktopRegistry) {
            return 'desktop-cargo-registry-v1:shared';
        }
        if (match.groups?.shard) {
            return `native-x64:${match.groups.shard}`;
        }
        if (match.groups?.winShard) {
            return `native-win-x64:${match.groups.winShard}`;
        }
        if (match.groups?.armShard) {
            return `native-arm64:${match.groups.armShard}`;
        }
        if (match.groups?.releaseDeps) {
            return `release-deps:${match.groups.releaseDeps}`;
        }
        if (match.groups?.rolling) {
            return `rolling:${match.groups.rolling}`;
        }
        if (key.startsWith('v3-rust-wasm-pr-')) {
            return 'rust-wasm-pr:Linux-x64';
        }
        if (key.startsWith('v3-rust-wasm-')) {
            return 'rust-wasm:Linux-x64';
        }
    }
    return null;
}

/**
 * Parses concatenated JSON objects emitted by `gh api --paginate`.
 *
 * @param {string} raw
 * @returns {unknown[]}
 */
export function parsePaginatedJsonObjects(raw) {
    const trimmed = raw.trim();
    if (!trimmed) {
        return [];
    }
    try {
        const parsed = JSON.parse(trimmed);
        return Array.isArray(parsed) ? parsed : [parsed];
    } catch {
        // Multi-page `gh api --paginate` concatenates JSON objects across pages.
    }
    const objects = [];
    let depth = 0;
    let inString = false;
    let escaped = false;
    let start = -1;
    for (let index = 0; index < trimmed.length; index += 1) {
        const ch = trimmed[index];
        if (inString) {
            if (escaped) {
                escaped = false;
            } else if (ch === '\\') {
                escaped = true;
            } else if (ch === '"') {
                inString = false;
            }
            continue;
        }
        if (ch === '"') {
            inString = true;
            continue;
        }
        if (ch === '{') {
            if (depth === 0) {
                start = index;
            }
            depth += 1;
        } else if (ch === '}') {
            depth -= 1;
            if (depth === 0 && start >= 0) {
                objects.push(JSON.parse(trimmed.slice(start, index + 1)));
                start = -1;
            } else if (depth < 0) {
                throw new Error('Malformed paginated JSON output from GitHub API.');
            }
        }
    }
    if (depth !== 0) {
        throw new Error('Incomplete paginated JSON output from GitHub API.');
    }
    return objects;
}

/**
 * Selects superseded `refs/heads/main` Rust cache entries to delete, keeping
 * the newest entry per `(family, version)` bucket.
 *
 * @param {ReadonlyArray<{
 *   id: number,
 *   ref: string,
 *   key: string,
 *   version: string,
 *   size_in_bytes: number,
 *   created_at: string,
 * }>} caches
 * @param {{ policyMode?: 'desktop-focus' | 'full' }} [options]
 */
export function planMainCachePrune(caches, { policyMode = CI_POLICY_MODE } = {}) {
    /** @type {Map<string, Array<{id: number, ref: string, key: string, version: string, size_in_bytes: number, created_at: string, createdMs: number, family: string}>>} */
    const buckets = new Map();
    const skipped = [];

    for (const entry of caches) {
        if (
            !entry ||
            entry.ref !== MAIN_REF ||
            !Number.isSafeInteger(entry.id) ||
            entry.id <= 0 ||
            typeof entry.key !== 'string' ||
            typeof entry.version !== 'string' ||
            !entry.version ||
            typeof entry.created_at !== 'string'
        ) {
            skipped.push(entry?.key ?? '<invalid>');
            continue;
        }
        const createdMs = Date.parse(entry.created_at);
        if (!Number.isFinite(createdMs)) {
            skipped.push(entry.key);
            continue;
        }
        const family = classifyMainRustCacheFamily(entry.key, { policyMode });
        if (!family) {
            skipped.push(entry.key);
            continue;
        }
        const bucketKey = `${family}@${entry.version}`;
        const list = buckets.get(bucketKey) ?? [];
        list.push({ ...entry, createdMs, family });
        buckets.set(bucketKey, list);
    }

    const keep = [];
    const prune = [];
    for (const entries of buckets.values()) {
        entries.sort((left, right) => {
            if (right.createdMs !== left.createdMs) {
                return right.createdMs - left.createdMs;
            }
            return right.id - left.id;
        });
        if (entries[0]?.family.startsWith('retired:')) {
            prune.push(...entries);
            continue;
        }
        const [newest, ...superseded] = entries;
        if (newest) {
            keep.push(newest);
        }
        prune.push(...superseded);
    }

    prune.sort((left, right) => left.family.localeCompare(right.family) || right.size_in_bytes - left.size_in_bytes);
    const reclaimBytes = prune.reduce((sum, entry) => sum + (Number.isFinite(entry.size_in_bytes) ? entry.size_in_bytes : 0), 0);

    return { keep, prune, skippedCount: skipped.length, reclaimBytes };
}

/**
 * @param {string} command
 * @param {readonly string[]} args
 */
function defaultRunCommand(command, args) {
    const res = spawnSync(command, [...args], {
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'pipe'],
    });
    if (res.error) {
        return { status: 127, stdout: '', stderr: res.error.message };
    }
    return {
        status: res.status ?? 1,
        stdout: res.stdout ?? '',
        stderr: res.stderr ?? '',
    };
}

/**
 * @param {{
 *   repo?: string,
 *   dryRun?: boolean,
 *   runCommand?: typeof defaultRunCommand,
 * }} [options]
 */
export function executeMainCachePrune({ repo = CANONICAL_REPOSITORY, dryRun = false, runCommand = defaultRunCommand } = {}) {
    if (repo !== CANONICAL_REPOSITORY) {
        throw new Error(`Refusing to prune caches for non-canonical repository: ${repo}`);
    }
    const listRes = runCommand('gh', ['api', '--paginate', `repos/${repo}/actions/caches?ref=${MAIN_REF}&per_page=100`]);
    if (listRes.status !== 0) {
        throw new Error(`Failed to list main caches: ${listRes.stderr.trim() || `exit ${listRes.status}`}`);
    }

    const allCaches = [];
    for (const page of parsePaginatedJsonObjects(listRes.stdout)) {
        if (page && typeof page === 'object' && 'actions_caches' in page && Array.isArray(page.actions_caches)) {
            allCaches.push(...page.actions_caches);
        }
    }

    const plan = planMainCachePrune(allCaches);
    const deleted = [];
    const alreadyGone = [];

    if (!dryRun) {
        for (const entry of plan.prune) {
            const delRes = runCommand('gh', ['api', '-X', 'DELETE', `repos/${repo}/actions/caches/${entry.id}`]);
            if (delRes.status === 0) {
                deleted.push(entry);
            } else if (/404|Not Found/iu.test(delRes.stderr)) {
                alreadyGone.push(entry);
            } else {
                throw new Error(`Failed to delete cache ${entry.id} (${entry.key}): ${delRes.stderr.trim() || `exit ${delRes.status}`}`);
            }
        }
    }

    return {
        repository: repo,
        dryRun,
        totalMainCaches: allCaches.length,
        keptCount: plan.keep.length,
        prunedCount: dryRun ? plan.prune.length : deleted.length,
        alreadyGoneCount: alreadyGone.length,
        reclaimBytes: plan.reclaimBytes,
        prune: plan.prune,
    };
}

const isDirectRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isDirectRun) {
    const argv = process.argv.slice(2);
    const dryRun = argv.includes('--dry-run');
    const json = argv.includes('--json');
    const result = executeMainCachePrune({ dryRun });
    if (json) {
        process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
    } else {
        const reclaimMib = (result.reclaimBytes / 1048576).toFixed(1);
        process.stdout.write(
            `prune-main-caches (${result.dryRun ? 'dry-run' : 'applied'}): scanned ${result.totalMainCaches} main cache(s), ` +
                `kept ${result.keptCount} active Rust cache(s), ${result.dryRun ? 'would delete' : 'deleted'} ${result.prunedCount} ` +
                `(${reclaimMib} MiB)${result.alreadyGoneCount > 0 ? `, already evicted: ${result.alreadyGoneCount}` : ''}.\n`,
        );
        for (const entry of result.prune) {
            process.stdout.write(`- [${entry.id}] ${(entry.size_in_bytes / 1048576).toFixed(1)} MiB (${entry.created_at}) ${entry.key}\n`);
        }
    }
}
