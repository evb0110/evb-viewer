import { readFileSync } from 'node:fs';
import {
    CANONICAL_REPOSITORY,
    classifyMainRustCacheFamily,
    executeMainCachePrune,
    MAIN_REF,
    planMainCachePrune,
} from '@scripts/ci/prune-main-caches.mjs';
import * as v from 'valibot';
import { describe, expect, it } from 'vitest';
import { parse as parseYaml } from 'yaml';

describe('prune-main-caches classification', () => {
    it('classifies anchored desktop-native, registry, native Rust, WASM Rust, rolling, and retired main cache keys', () => {
        expect(
            classifyMainRustCacheFamily('desktop-cargo-v2-desktop-test-x86_64-unknown-linux-gnu-Linux-X64-95955320-2ea39984-aabbccdd'),
        ).toBe('desktop-cargo-v2:desktop-test-x86_64-unknown-linux-gnu-linux-x64');
        expect(
            classifyMainRustCacheFamily('desktop-cargo-v2-desktop-clippy-x86_64-unknown-linux-gnu-Linux-X64-95955320-2ea39984-aabbccdd'),
        ).toBe('desktop-cargo-v2:desktop-clippy-x86_64-unknown-linux-gnu-linux-x64');
        expect(
            classifyMainRustCacheFamily('desktop-cargo-v2-desktop-check-x86_64-pc-windows-msvc-Windows-X64-16ca5900-17e037c5-aabbccdd'),
        ).toBe('desktop-cargo-v2:desktop-check-x86_64-pc-windows-msvc-windows-x64');
        expect(
            classifyMainRustCacheFamily('desktop-cargo-v2-desktop-debug-aarch64-apple-darwin-macOS-ARM64-5470a344-2ea39984-aabbccdd'),
        ).toBe('desktop-cargo-v2:desktop-debug-aarch64-apple-darwin-macos-arm64');
        expect(
            classifyMainRustCacheFamily(
                'desktop-cargo-v2-desktop-win-release-x86_64-pc-windows-msvc-Windows-X64-16ca5900-17e037c5-aabbccdd',
            ),
        ).toBe('desktop-cargo-v2:desktop-win-release-x86_64-pc-windows-msvc-windows-x64');
        expect(classifyMainRustCacheFamily('desktop-cargo-registry-v1-e51f6921')).toBe('desktop-cargo-registry-v1:shared');
        expect(classifyMainRustCacheFamily('desktop-cargo-registry-v1-Linux-X64-e51f6921')).toMatch(/^retired:/u);
        expect(
            classifyMainRustCacheFamily('desktop-cargo-v2-desktop-debug-x86_64-pc-windows-msvc-Windows-X64-16ca5900-17e037c5-aabbccdd'),
        ).toMatch(/^retired:/u);
        expect(
            classifyMainRustCacheFamily('desktop-cargo-v1-desktop-clippy-x86_64-unknown-linux-gnu-Linux-X64-95955320-2ea39984-aabbccdd'),
        ).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('v0-rust-desktop-native-debug-v2-x86_64-unknown-linux-gnu-Linux-x64-95955320-2ea39984')).toMatch(
            /^retired:/u,
        );
        expect(classifyMainRustCacheFamily('v0-rust-desktop-native-debug-v2-aarch64-apple-darwin-Darwin-arm64-5470a344-2ea39984')).toMatch(
            /^retired:/u,
        );
        expect(
            classifyMainRustCacheFamily('v0-rust-desktop-native-win-release-v2-x86_64-pc-windows-msvc-Windows_NT-x64-16ca5900-17e037c5'),
        ).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('apt-desktop-v1-Linux-X64-ubuntu-22.04-fontconfig-freetype-wayland-xkbcommon')).toMatch(
            /^retired:/u,
        );
        expect(classifyMainRustCacheFamily('v0-rust-desktop-native-x86_64-unknown-linux-gnu-Linux-x64-95955320-2ea39984')).toMatch(
            /^retired:/u,
        );
        expect(classifyMainRustCacheFamily('v0-rust-desktop-native-aarch64-apple-darwin-Darwin-arm64-5470a344-2ea39984')).toMatch(
            /^retired:/u,
        );
        expect(classifyMainRustCacheFamily('v0-rust-desktop-native-x86_64-pc-windows-msvc-Windows_NT-x64-16ca5900-17e037c5')).toMatch(
            /^retired:/u,
        );
        expect(classifyMainRustCacheFamily('v0-rust-native-test-fast-v3-Linux-x64-0dd2f6ac-3f846d66')).toBe(
            'native-x64:native-test-fast-v3',
        );
        expect(classifyMainRustCacheFamily('v0-rust-native-ci-linux-x64-Linux-x64-0dd2f6ac-3f846d66')).toBe(
            'native-x64:native-ci-linux-x64',
        );
        expect(classifyMainRustCacheFamily('v0-rust-scan-cleanup-catastrophe-v2-Linux-x64-0dd2f6ac-3f846d66', { policyMode: 'full' })).toBe(
            'native-x64:scan-cleanup-catastrophe-v2',
        );
        expect(classifyMainRustCacheFamily('v0-rust-scan-cleanup-oracle-Linux-x64-0dd2f6ac-3f846d66')).toBe(
            'native-x64:scan-cleanup-oracle',
        );
        expect(classifyMainRustCacheFamily('v0-rust-windows-native-ci-v2-Windows_NT-x64-0dd2f6ac-3f846d66')).toBe(
            'native-win-x64:windows-native-ci-v2',
        );
        expect(classifyMainRustCacheFamily('v0-rust-arm64-native-test-fast-Linux-arm64-0dd2f6ac-3f846d66')).toBe(
            'native-arm64:arm64-native-test-fast',
        );
        for (const part of ['', '-engine']) {
            const family = `release-deps-v1-release-aarch64-apple-darwin${part}-Darwin-arm64`;
            expect(classifyMainRustCacheFamily(`v0-rust-${family}-0dd2f6ac-3f846d66`)).toBe('release-deps:' + family);
        }
        expect(classifyMainRustCacheFamily('v0-rust-release-deps-v1-release-x86_64-pc-windows-msvc-Windows_NT-x64-0dd2f6ac-3f846d66')).toBe(
            'release-deps:release-deps-v1-release-x86_64-pc-windows-msvc-Windows_NT-x64',
        );
        expect(
            classifyMainRustCacheFamily(
                'v3-rust-wasm-6e920e18bd86871b05a92eac61198170df7c8a17633d7c950e8ad0abd2de8c33-Linux-x64-0dd2f6ac-a6b332cc',
                { policyMode: 'full' },
            ),
        ).toBe('rust-wasm:Linux-x64');
        expect(
            classifyMainRustCacheFamily(
                'v3-rust-wasm-pr-6e920e18bd86871b05a92eac61198170df7c8a17633d7c950e8ad0abd2de8c33-Linux-x64-0dd2f6ac-a6b332cc',
                { policyMode: 'full' },
            ),
        ).toBe('rust-wasm-pr:Linux-x64');
        expect(classifyMainRustCacheFamily('vitest-modules-unit-app-v1-Linux-X64-abc-123')).toBe('rolling:vitest-modules-unit-app-v1');
        expect(classifyMainRustCacheFamily('native-tools-v3-ubuntu-26.04-Linux-X64-db1004f6')).toBe(
            'rolling:native-tools-v3-ubuntu-26.04-Linux-X64',
        );
        expect(classifyMainRustCacheFamily('windows-job-launcher-Windows-X64-613d93fa')).toBe('rolling:windows-job-launcher-Windows-X64');
        expect(classifyMainRustCacheFamily('native-fuzz-v2-Linux-X64-nightly-2026-12-01-abcdef12')).toBe(
            'rolling:native-fuzz-v2-Linux-X64',
        );
        expect(classifyMainRustCacheFamily('v0-rust-desktop-native-aarch64-pc-windows-msvc-Windows_NT-arm64-3daeeec9-9d45c004')).toMatch(
            /^retired:/u,
        );
        expect(classifyMainRustCacheFamily('v0-rust-other-Linux-x64-0dd2f6ac-3f846d66')).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('v0-rust-native-test-fast-Linux-x64-0dd2f6ac-3f846d66')).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('v0-rust-native-test-fast-v2-Linux-x64-0dd2f6ac-3f846d66')).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('v0-rust-scan-cleanup-catastrophe-Linux-x64-0dd2f6ac-3f846d66')).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('v0-rust-windows-native-ci-Windows_NT-x64-0dd2f6ac-3f846d66')).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('v0-rust-arm64-other-Linux-arm64-0dd2f6ac-3f846d66')).toMatch(/^retired:/u);
        expect(
            classifyMainRustCacheFamily(
                'v2-rust-wasm-6e920e18bd86871b05a92eac61198170df7c8a17633d7c950e8ad0abd2de8c33-Linux-x64-0dd2f6ac-a6b332cc',
            ),
        ).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('electron-native-v2-ubuntu-26.04-Linux-X64-abcdef')).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('pnpm-store-v2-Linux-arm64-642fc4d8058e8d73')).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('pnpm-store-v2-macOS-arm64-642fc4d8058e8d73')).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('pnpm-store-v2-Windows-x64-642fc4d8058e8d73')).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('pnpm-store-v2-Windows-arm64-642fc4d8058e8d73')).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('electron-bin-v2-macOS-ARM64-44.9.1')).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('electron-bin-v2-Windows-X64-44.9.1')).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('toolchain-v1-macOS-ARM64-node-26.13.0-pnpm-d7ec9d')).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('toolchain-v1-Windows-X64-node-26.13.0-pnpm-none')).toMatch(/^retired:/u);
        expect(classifyMainRustCacheFamily('toolchain-v1-Linux-ARM64-node-26.13.0-pnpm-d7ec9d')).toMatch(/^retired:/u);
        expect(
            classifyMainRustCacheFamily(
                'v3-rust-wasm-707b62d892207ae9d3dbbf7a20042608038d35d9b0803bfc2dff2df3b6a56a93-Darwin-arm64-60edccd3-fca20a1e',
            ),
        ).toMatch(/^retired:/u);
        expect(
            classifyMainRustCacheFamily(
                'v3-rust-wasm-707b62d892207ae9d3dbbf7a20042608038d35d9b0803bfc2dff2df3b6a56a93-Windows_NT-x64-60edccd3-fca20a1e',
            ),
        ).toMatch(/^retired:/u);
    });

    it('pauses daily-only non-desktop intermediate caches under desktop-focus and restores them under full mode', () => {
        const pausedUnderDesktopFocus = [
            'v3-rust-wasm-6e920e18bd86871b05a92eac61198170df7c8a17633d7c950e8ad0abd2de8c33-Linux-x64-0dd2f6ac-a6b332cc',
            'v3-rust-wasm-pr-6e920e18bd86871b05a92eac61198170df7c8a17633d7c950e8ad0abd2de8c33-Linux-x64-0dd2f6ac-a6b332cc',
            'wasm-pr-v1-Linux-50c09dfd46b81a3dd82b94e8516a803f2281aa52e3dd123b99a8f22855579d53-ffb28b57',
            'wasm-simd-oracle-pr-v1-Linux-50c09dfd46b81a3dd82b94e8516a803f2281aa52e3dd123b99a8f22855579d53-2083514b',
            'v0-rust-scan-cleanup-catastrophe-v2-Linux-x64-0dd2f6ac-3f846d66',
        ];
        for (const key of pausedUnderDesktopFocus) {
            expect(classifyMainRustCacheFamily(key, { policyMode: 'desktop-focus' }), key).toMatch(/^retired:desktop-focus:/u);
            expect(classifyMainRustCacheFamily(key, { policyMode: 'full' }) ?? '', key).not.toMatch(/^retired:/u);
        }
        // Final built wasm-v6, release-deps-v1, gradle-v1, native-ci-linux-x64, and windows-native-ci-v2 stay protected in both modes.
        expect(classifyMainRustCacheFamily('wasm-v6-Linux-50c09dfd-ffb28b57', { policyMode: 'desktop-focus' })).toBeNull();
        expect(classifyMainRustCacheFamily('gradle-v1-Linux-X64-f13d67948f20bd0d', { policyMode: 'desktop-focus' })).toBe(
            'rolling:gradle-v1-Linux-X64',
        );
        expect(
            classifyMainRustCacheFamily('v0-rust-native-ci-linux-x64-Linux-x64-0dd2f6ac-3f846d66', {
                policyMode: 'desktop-focus',
            }),
        ).toBe('native-x64:native-ci-linux-x64');
        expect(
            classifyMainRustCacheFamily('v0-rust-windows-native-ci-v2-Windows_NT-x64-0dd2f6ac-3f846d66', {
                policyMode: 'desktop-focus',
            }),
        ).toBe('native-win-x64:windows-native-ci-v2');
        expect(
            classifyMainRustCacheFamily('v0-rust-release-deps-v1-release-aarch64-apple-darwin-Darwin-arm64-0dd2f6ac-3f846d66', {
                policyMode: 'desktop-focus',
            }),
        ).toBe('release-deps:release-deps-v1-release-aarch64-apple-darwin-Darwin-arm64');
    });

    it('never classifies lookup-only WASM, apt, Linux x64 toolchain/pnpm, or unknown caches', () => {
        for (const key of [
            'wasm-v6-Linux-50c09dfd46b81a3dd82b94e8516a803f2281aa52e3dd123b99a8f22855579d53-ffb28b57',
            'wasm-simd-oracle-v1-Linux-50c09dfd46b81a3dd82b94e8516a803f2281aa52e3dd123b99a8f22855579d53-2083514b',
            'apt-debs-v2-Linux-X64-resolute-20261214.36.1-pdf-ffmpeg-47e6177f2c3f5052-5014569a',
            'toolchain-v1-Linux-X64-node-26.13.0-pnpm-none',
            'pnpm-store-v2-Linux-x64-642fc4d8058e8d73',
            'v0-rust-unknown-custom-Linux-x64-0dd2f6ac-3f846d66',
        ]) {
            expect(classifyMainRustCacheFamily(key), key).toBeNull();
        }
    });
});

describe('planMainCachePrune and executeMainCachePrune', () => {
    it('keeps the newest entry per (family, version) bucket and ignores non-main refs', () => {
        const plan = planMainCachePrune([
            {
                id: 100,
                ref: MAIN_REF,
                key: 'desktop-cargo-v2-desktop-test-x86_64-unknown-linux-gnu-Linux-X64-95955320-9d45c004-11111111',
                version: 'ver-a',
                size_in_bytes: 1_100_000_000,
                created_at: '2026-12-20T05:00:00Z',
            },
            {
                id: 101,
                ref: MAIN_REF,
                key: 'desktop-cargo-v2-desktop-test-x86_64-unknown-linux-gnu-Linux-X64-95955320-2ea39984-22222222',
                version: 'ver-a',
                size_in_bytes: 1_250_000_000,
                created_at: '2026-12-20T07:00:00Z',
            },
            {
                id: 102,
                ref: MAIN_REF,
                key: 'desktop-cargo-v2-desktop-test-x86_64-unknown-linux-gnu-Linux-X64-95955320-11111111-33333333',
                version: 'ver-b',
                size_in_bytes: 900_000_000,
                created_at: '2026-12-20T04:00:00Z',
            },
            {
                id: 103,
                ref: 'refs/pull/2557/merge',
                key: 'desktop-cargo-v2-desktop-test-x86_64-unknown-linux-gnu-Linux-X64-95955320-aaaaaaaa-44444444',
                version: 'ver-a',
                size_in_bytes: 950_000_000,
                created_at: '2026-12-20T03:00:00Z',
            },
            {
                id: 104,
                ref: MAIN_REF,
                key: 'wasm-v6-Linux-abc-def',
                version: 'ver-wasm',
                size_in_bytes: 55_000_000,
                created_at: '2026-12-20T01:00:00Z',
            },
        ]);

        expect(plan.keep.map((entry) => entry.id).sort((a, b) => a - b)).toEqual([101, 102]);
        expect(plan.prune.map((entry) => entry.id)).toEqual([100]);
        expect(plan.reclaimBytes).toBe(1_100_000_000);
        expect(plan.skippedCount).toBe(2);
    });

    it('refuses non-canonical repositories, supports dry-run, and tolerates 404 already-evicted entries', () => {
        expect(() => executeMainCachePrune({ repo: 'someone/else', dryRun: true })).toThrow(/non-canonical repository/u);

        const deletedIds: number[] = [];
        const runner = (_cmd: string, args: readonly string[]) => {
            if (args[0] === 'api' && args[1] === '--paginate') {
                return {
                    status: 0,
                    stdout: JSON.stringify({
                        actions_caches: [
                            {
                                id: 201,
                                ref: MAIN_REF,
                                key: 'v0-rust-native-test-fast-v3-Linux-x64-0dd2f6ac-11111111',
                                version: 'v1',
                                size_in_bytes: 900_000_000,
                                created_at: '2026-12-20T01:00:00Z',
                            },
                            {
                                id: 202,
                                ref: MAIN_REF,
                                key: 'v0-rust-native-test-fast-v3-Linux-x64-0dd2f6ac-22222222',
                                version: 'v1',
                                size_in_bytes: 910_000_000,
                                created_at: '2026-12-20T02:00:00Z',
                            },
                            {
                                id: 203,
                                ref: MAIN_REF,
                                key: 'v0-rust-native-test-fast-v3-Linux-x64-0dd2f6ac-33333333',
                                version: 'v1',
                                size_in_bytes: 920_000_000,
                                created_at: '2026-12-20T03:00:00Z',
                            },
                            {
                                id: 204,
                                ref: MAIN_REF,
                                key: 'v0-rust-other-Linux-x64-0dd2f6ac-44444444',
                                version: 'v1',
                                size_in_bytes: 724_000_000,
                                created_at: '2026-12-20T04:00:00Z',
                            },
                        ],
                    }),
                    stderr: '',
                };
            }
            if (args[1] === '-X' && args[2] === 'DELETE') {
                const id = Number(args[3]?.split('/').at(-1));
                deletedIds.push(id);
                if (id === 201) {
                    return { status: 1, stdout: '', stderr: 'gh: Not Found (HTTP 404)' };
                }
                return { status: 0, stdout: '', stderr: '' };
            }
            return { status: 1, stdout: '', stderr: `unexpected ${args.join(' ')}` };
        };

        const dry = executeMainCachePrune({ repo: CANONICAL_REPOSITORY, dryRun: true, runCommand: runner });
        expect(dry.prunedCount).toBe(3);
        expect(deletedIds).toEqual([]);

        const applied = executeMainCachePrune({ repo: CANONICAL_REPOSITORY, dryRun: false, runCommand: runner });
        expect(applied.prunedCount).toBe(2);
        expect(applied.alreadyGoneCount).toBe(1);
        expect(deletedIds.sort((a, b) => a - b)).toEqual([201, 202, 204]);
    });

    it('triggers cache-cleanup on every main cache-saving workflow without cancelling in-flight prunes', () => {
        const schema = v.looseObject({
            on: v.looseObject({
                workflow_run: v.looseObject({
                    workflows: v.array(v.string()),
                    branches: v.array(v.string()),
                    types: v.array(v.string()),
                }),
            }),
            jobs: v.looseObject({
                prune_superseded_main_caches: v.looseObject({
                    if: v.string(),
                    concurrency: v.looseObject({
                        group: v.string(),
                        'cancel-in-progress': v.boolean(),
                    }),
                }),
            }),
        });
        const workflow = v.parse(schema, parseYaml(readFileSync('.github/workflows/cache-cleanup.yml', 'utf8')));
        expect(workflow.on.workflow_run.workflows).toEqual(['CI', 'CI Nightly', 'Platform Breakpoint', 'Warm CI Caches', 'Release']);
        expect(workflow.on.workflow_run.branches).toEqual(['main']);
        expect(workflow.on.workflow_run.types).toEqual(['completed']);
        const job = workflow.jobs.prune_superseded_main_caches;
        expect(job.concurrency).toEqual({ group: 'cache-cleanup-main', 'cancel-in-progress': false });
        expect(job.if).toContain("github.event.workflow_run.conclusion == 'success'");
        expect(job.if).toContain("github.event.workflow_run.conclusion == 'failure'");
        expect(job.if).toContain("github.event.workflow_run.head_branch == 'main'");
    });
});
