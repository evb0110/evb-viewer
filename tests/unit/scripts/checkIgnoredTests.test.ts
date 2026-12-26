import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
    auditIgnoredTests,
    EXCLUDED_MANIFEST_REGISTRY,
    LANE_IGNORED_TESTS,
    MANUAL_IGNORED_TESTS,
    parseCargoWorkspaceExcludes,
    SUBPROCESS_FIXTURE_TESTS,
} from '../../../scripts/ci/check-ignored-tests.mjs';

const SCRIPT = path.resolve(process.cwd(), 'scripts/ci/check-ignored-tests.mjs');
const tempRoots: string[] = [];

afterEach(() => {
    for (const root of tempRoots.splice(0)) {
        rmSync(root, { recursive: true, force: true });
    }
});

function createTempRepo(): string {
    const root = mkdtempSync(path.join(tmpdir(), 'evb-ignored-tests-'));
    tempRoots.push(root);
    return root;
}

function writeRepoFile(root: string, relPath: string, content: string): void {
    const abs = path.join(root, relPath);
    mkdirSync(path.dirname(abs), { recursive: true });
    writeFileSync(abs, content, 'utf8');
}

describe('ignored Rust tests and excluded Cargo manifest gate', () => {
    it('passes on the real repository across all, native, and desktop scopes', () => {
        for (const scope of ['all', 'native', 'desktop'] as const) {
            const result = auditIgnoredTests(process.cwd(), { scope });
            expect(result.violations, `scope=${scope}`).toEqual([]);
            expect(result.counts.total, `scope=${scope}`).toBeGreaterThan(0);

            const cli = spawnSync(process.execPath, [SCRIPT, '--scope', scope], { encoding: 'utf8' });
            expect(cli.status, cli.stderr).toBe(0);
            expect(cli.stdout).toContain(`scope=${scope}`);
        }

        expect(Object.keys(LANE_IGNORED_TESTS).length).toBeGreaterThan(0);
        expect(Object.keys(SUBPROCESS_FIXTURE_TESTS).length).toBeGreaterThan(0);
        expect(Object.keys(MANUAL_IGNORED_TESTS).length).toBeGreaterThan(0);
        expect(Object.keys(EXCLUDED_MANIFEST_REGISTRY).length).toBeGreaterThan(0);
    });

    it('parses workspace exclude arrays cleanly', () => {
        const toml = [
            '[workspace]',
            'members = ["a", "b"]',
            'exclude = [',
            '    "crate-one",',
            '    "vendor/crate-two",',
            ']',
            '',
            '[package]',
            'exclude = ["ignored-package-level"]',
        ].join('\n');
        expect(parseCargoWorkspaceExcludes(toml)).toEqual(['crate-one', 'vendor/crate-two']);
    });

    it('rejects an uncategorized #[ignore] test in native/ or desktop/', () => {
        const root = createTempRepo();
        writeRepoFile(root, 'native/sample/src/lib.rs', '#[test]\n#[ignore = "forgot to wire in CI"]\nfn forgotten_native_test() {}\n');
        writeRepoFile(root, 'desktop/src/sample.rs', '#[test]\n#[ignore]\nfn bare_desktop_ignore() {}\n');

        const result = auditIgnoredTests(root, {
            laneIgnoredTests: {},
            subprocessFixtures: {},
            manualIgnoredTests: {},
            excludedManifestRegistry: {},
        });
        expect(result.violations).toHaveLength(2);
        expect(result.violations[0]).toContain('desktop/src/sample.rs::bare_desktop_ignore');
        expect(result.violations[1]).toContain('native/sample/src/lib.rs::forgotten_native_test');
    });

    it('accepts evb-engine tagged desktop tests, named lanes, subprocess fixtures, and reasoned manual tests', () => {
        const root = createTempRepo();
        writeRepoFile(root, '.github/workflows/ci-nightly.yml', 'jobs:\n  heavy_lane:\n    steps:\n      - run: cargo test heavy_case\n');
        writeRepoFile(root, 'native/sample/src/lib.rs', '#[test]\n#[ignore]\nfn heavy_case() {}\n');
        writeRepoFile(root, 'native/launcher/src/lib.rs', '#[test]\n#[ignore]\nfn helper_child() {}\n');
        writeRepoFile(root, 'desktop/src/engine_case.rs', '#[test]\n#[ignore = "requires evb-engine"]\nfn runs_with_engine() {}\n');
        writeRepoFile(root, 'desktop/src/bench.rs', '#[test]\n#[ignore = "manual benchmark"]\nfn hand_bench() {}\n');

        const result = auditIgnoredTests(root, {
            laneIgnoredTests: {
                'native/sample/src/lib.rs::heavy_case': {
                    workflow: '.github/workflows/ci-nightly.yml',
                    jobId: 'heavy_lane',
                    needle: 'heavy_case',
                },
            },
            subprocessFixtures: {
                'native/launcher/src/lib.rs::helper_child': 'spawned by parent launcher test',
            },
            manualIgnoredTests: {
                'desktop/src/bench.rs::hand_bench': 'manual performance measurement',
            },
            excludedManifestRegistry: {},
        });
        expect(result.violations).toEqual([]);
        expect(result.counts).toEqual({
            total: 4,
            desktopEngineLane: 1,
            namedLane: 1,
            subprocessFixture: 1,
            manual: 1,
        });
    });

    it('rejects empty manual reasons, stale entries, and broken workflow references', () => {
        const root = createTempRepo();
        writeRepoFile(root, '.github/workflows/ci-nightly.yml', 'jobs:\n  other_job:\n    steps: []\n');
        writeRepoFile(root, 'native/sample/src/lib.rs', '#[test]\n#[ignore]\nfn manual_without_reason() {}\n');
        writeRepoFile(root, 'native/sample/src/lane.rs', '#[test]\n#[ignore]\nfn missing_from_workflow() {}\n');

        const result = auditIgnoredTests(root, {
            laneIgnoredTests: {
                'native/sample/src/lane.rs::missing_from_workflow': {
                    workflow: '.github/workflows/ci-nightly.yml',
                    jobId: 'missing_job',
                    needle: 'missing_from_workflow',
                },
            },
            subprocessFixtures: {},
            manualIgnoredTests: {
                'native/sample/src/lib.rs::manual_without_reason': '   ',
                'native/sample/src/gone.rs::deleted_test': 'no longer exists',
            },
            excludedManifestRegistry: {},
        });
        expect(result.violations.join('\n')).toContain('must state a non-empty reason');
        expect(result.violations.join('\n')).toContain('Stale MANUAL_IGNORED_TESTS entry native/sample/src/gone.rs::deleted_test');
        expect(result.violations.join('\n')).toContain('is not referenced in .github/workflows/ci-nightly.yml');
    });

    it('rejects uncategorized excluded manifests, no-tests crates that gain tests, and missing lane wiring', () => {
        const root = createTempRepo();
        writeRepoFile(root, 'native/Cargo.toml', '[workspace]\nmembers = []\nexclude = ["unregistered", "empty-wrapper", "wired-crate"]\n');
        writeRepoFile(root, 'native/unregistered/src/lib.rs', 'pub fn x() {}\n');
        writeRepoFile(root, 'native/empty-wrapper/src/lib.rs', '#[test]\nfn newly_added_test() {}\n');
        writeRepoFile(root, 'native/wired-crate/src/lib.rs', '#[test]\nfn unit_case() {}\n');
        writeRepoFile(root, '.github/workflows/ci.yml', 'jobs:\n  rust:\n    steps: []\n');

        const result = auditIgnoredTests(root, {
            laneIgnoredTests: {},
            subprocessFixtures: {},
            manualIgnoredTests: {},
            excludedManifestRegistry: {
                'native/empty-wrapper': { kind: 'no-tests', reason: 'wrapper only' },
                'native/wired-crate': {
                    kind: 'lane',
                    workflow: '.github/workflows/ci.yml',
                    jobId: 'native_excluded_crates',
                    needle: '-p wired-crate',
                    reason: 'wired in CI',
                },
                'native/stale-crate': { kind: 'no-tests', reason: 'removed from exclude' },
            },
        });
        const joined = result.violations.join('\n');
        expect(joined).toContain('Uncategorized excluded Cargo crate native/unregistered');
        expect(joined).toContain('native/empty-wrapper is marked no-tests but contains #[test] functions');
        expect(joined).toContain('Excluded crate native/wired-crate declares .github/workflows/ci.yml (native_excluded_crates)');
        expect(joined).toContain('Stale EXCLUDED_MANIFEST_REGISTRY entry native/stale-crate');
    });
});
