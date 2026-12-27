import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';

const shardsModulePath = resolve(process.cwd(), 'scripts/ci/desktop-test-shards.mjs');

interface IBinaryRecord {
    id: string;
    packageName: string;
    targetName: string;
    targetKind: string;
    relPath: string;
    sha256: string;
}

interface ILanePlan {
    estimatedMs: number;
    testCount: number;
    needsExtras: boolean;
    targets: Array<{ binaryId: string; tests: string[] }>;
}

interface IDesktopTestManifest {
    schemaVersion: number;
    headSha: string;
    target: string;
    desktopCrates: string[];
    mainBinaryId: string;
    mainTestRelPath: string;
    mainTestSha256: string;
    testBinaries: IBinaryRecord[];
    helperBinaries: IBinaryRecord[];
    hasExtras: boolean;
    totalRunnableCount: number;
    totalIgnoredCount: number;
    allRunnableTests: string[];
    lanes: Record<string, ILanePlan>;
    manifestSha256: string;
}

interface IDesktopTestShardsModule {
    ALL_TEST_LANE_IDS: readonly string[];
    EARLY_START_TESTS: readonly string[];
    LAYOUT_LANE_ID: string;
    LAYOUT_MATRIX_TESTS: readonly string[];
    MAIN_BINARY_ID: string;
    NORMAL_SHARD_IDS: readonly string[];
    ROUNDTRIP_LANE_ID: string;
    chunkTestArgs: (tests: readonly string[], maxBytes?: number) => string[][];
    parseCargoBuildJson: (
        jsonLines: string,
        desktopDir: string,
    ) => {
        testBinaries: Array<Omit<IBinaryRecord, 'sha256'> & { absPath: string }>;
        helperBinaries: Array<Omit<IBinaryRecord, 'sha256'> & { absPath: string }>;
    };
    parseLibtestOutput: (
        stdout: string,
        expectedTests: readonly string[],
    ) => { passed: string[]; failed: string[]; ignored: string[]; summaryPassed: number | null };
    parseTestList: (listing: string) => string[];
    planDesktopTestManifest: (input: {
        headSha: string;
        target: string;
        desktopCrates: readonly string[];
        testBinaries: readonly IBinaryRecord[];
        helperBinaries: readonly IBinaryRecord[];
        testsByBinary: Readonly<Record<string, readonly string[]>>;
        ignoredByBinary: Readonly<Record<string, readonly string[]>>;
    }) => IDesktopTestManifest;
    qualifiedTestId: (binaryId: string, testName: string) => string;
    verifyDesktopReceipts: (input: {
        manifest: IDesktopTestManifest;
        laneReceipts: ReadonlyArray<{
            laneId: string;
            headSha: string;
            manifestSha256: string;
            mainTestSha256: string;
            passedTests: readonly string[];
            failedTests: readonly string[];
        }>;
        roundtripReceipt?: {
            laneId: string;
            headSha: string;
            manifestSha256: string;
            mainTestSha256: string;
            scenarioCount: number;
            failedCount: number;
        } | null;
        expectedHeadSha?: string;
        expectedMainSha256?: string;
        requireRoundtrip?: boolean;
    }) => {
        totalRunnableCount: number;
        totalIgnoredCount: number;
        uniquePassedCount: number;
        mainTestSha256: string;
        perLaneCounts: Record<string, number>;
        roundtripScenarioCount: number;
    };
}

const {
    ALL_TEST_LANE_IDS,
    EARLY_START_TESTS,
    LAYOUT_LANE_ID,
    LAYOUT_MATRIX_TESTS,
    MAIN_BINARY_ID,
    NORMAL_SHARD_IDS,
    ROUNDTRIP_LANE_ID,
    chunkTestArgs,
    parseCargoBuildJson,
    parseLibtestOutput,
    parseTestList,
    planDesktopTestManifest,
    qualifiedTestId,
    verifyDesktopReceipts,
} = (await import(pathToFileURL(shardsModulePath).href)) as IDesktopTestShardsModule;

function makeSampleManifest() {
    const mainSha = 'a'.repeat(64);
    const libSha = 'b'.repeat(64);
    const helperSha = 'c'.repeat(64);
    const headSha = '1'.repeat(40);
    const mainTests = [
        ...LAYOUT_MATRIX_TESTS,
        ...EARLY_START_TESTS,
        'workspace::window::first_frame::the_first_frame_after_representative_changes_is_the_settled_one',
        'workspace::window::first_frame::the_toolbar_knows_the_exact_page_area_at_a_breakpoint',
        'workspace::session::tests::recovery::recovers_document',
        'workspace::session::tests::a_flat_test',
        'store::installed::tests::installs_cleanly',
        'viewport::input::gesture_tests::zoom_gesture',
        'viewport::controls::view::toggles_view',
        'viewport::editor::note::creates_note',
        'viewport::bookmarks::adds_bookmark',
        'store::tests::reads_store',
        'shell::catalog::lists_items',
    ];
    const libTests = ['theme::dark_palette_is_valid', 'store::atomic_write_roundtrip'];
    return planDesktopTestManifest({
        headSha,
        target: 'x86_64-unknown-linux-gnu',
        desktopCrates: ['evb-desktop'],
        testBinaries: [
            {
                id: MAIN_BINARY_ID,
                packageName: 'evb-desktop',
                targetName: 'evb-viewer-next',
                targetKind: 'bin',
                relPath: 'target/x86_64-unknown-linux-gnu/debug/deps/evb_viewer_next-deadbeef',
                sha256: mainSha,
            },
            {
                id: 'evb-desktop:lib:evb-desktop',
                packageName: 'evb-desktop',
                targetName: 'evb-desktop',
                targetKind: 'lib',
                relPath: 'target/x86_64-unknown-linux-gnu/debug/deps/evb_desktop-cafebabe',
                sha256: libSha,
            },
        ],
        helperBinaries: [
            {
                id: 'evb-desktop:example:fake-provider',
                packageName: 'evb-desktop',
                targetName: 'fake-provider',
                targetKind: 'example',
                relPath: 'target/x86_64-unknown-linux-gnu/debug/examples/fake-provider',
                sha256: helperSha,
            },
        ],
        testsByBinary: {
            [MAIN_BINARY_ID]: mainTests,
            'evb-desktop:lib:evb-desktop': libTests,
        },
        ignoredByBinary: {
            [MAIN_BINARY_ID]: ['roundtrip::adapter'],
            'evb-desktop:lib:evb-desktop': [],
        },
    });
}

function makePassingReceipts(manifest: IDesktopTestManifest) {
    const laneReceipts = ALL_TEST_LANE_IDS.map((laneId) => ({
        laneId,
        headSha: manifest.headSha,
        manifestSha256: manifest.manifestSha256,
        mainTestSha256: manifest.mainTestSha256,
        passedTests: manifest.lanes[laneId]!.targets.flatMap((t) => t.tests.map((name) => qualifiedTestId(t.binaryId, name))),
        failedTests: [],
    }));
    const roundtripReceipt = {
        laneId: ROUNDTRIP_LANE_ID,
        headSha: manifest.headSha,
        manifestSha256: manifest.manifestSha256,
        mainTestSha256: manifest.mainTestSha256,
        scenarioCount: 139,
        failedCount: 0,
    };
    return { laneReceipts, roundtripReceipt };
}

describe('desktop-test-shards', () => {
    it('parses Cargo JSON build output into test binaries and helper binaries', () => {
        const desktopDir = '/workspace/desktop';
        const lines = [
            JSON.stringify({
                reason: 'compiler-artifact',
                package_id: 'path+file:///workspace/desktop#evb-desktop@0.2.1',
                target: { name: 'evb-viewer-next', kind: ['bin'] },
                profile: { test: true },
                executable: '/workspace/desktop/target/x86_64-unknown-linux-gnu/debug/deps/evb_viewer_next-1234',
            }),
            JSON.stringify({
                reason: 'compiler-artifact',
                package_id: 'path+file:///workspace/desktop#evb-desktop@0.2.1',
                target: { name: 'fake-provider', kind: ['example'] },
                profile: { test: false },
                executable: '/workspace/desktop/target/x86_64-unknown-linux-gnu/debug/examples/fake-provider',
            }),
            JSON.stringify({
                reason: 'compiler-artifact',
                package_id: 'path+file:///workspace/desktop#evb-desktop@0.2.1',
                target: { name: 'evb-viewer-next', kind: ['bin'] },
                profile: { test: false },
                executable: '/workspace/desktop/target/x86_64-unknown-linux-gnu/debug/evb-viewer-next',
            }),
            'not json noise',
        ].join('\n');

        const parsed = parseCargoBuildJson(lines, desktopDir);
        expect(parsed.testBinaries).toHaveLength(1);
        expect(parsed.testBinaries[0]).toMatchObject({
            id: MAIN_BINARY_ID,
            relPath: 'target/x86_64-unknown-linux-gnu/debug/deps/evb_viewer_next-1234',
        });
        expect(parsed.helperBinaries.map((h) => h.id)).toEqual(['evb-desktop:bin:evb-viewer-next', 'evb-desktop:example:fake-provider']);
    });

    it('routes the full layout matrix to its own lane, keeps representative tests in normal shards, and balances by measured time', () => {
        const manifest = makeSampleManifest();

        expect(manifest.lanes[LAYOUT_LANE_ID]!.targets).toEqual([{ binaryId: MAIN_BINARY_ID, tests: [...LAYOUT_MATRIX_TESTS].sort() }]);
        expect(manifest.lanes[LAYOUT_LANE_ID]!.needsExtras).toBe(false);

        const normalMainTests = NORMAL_SHARD_IDS.flatMap((id) =>
            manifest.lanes[id]!.targets.filter((t) => t.binaryId === MAIN_BINARY_ID).flatMap((t) => t.tests),
        );
        expect(normalMainTests).toContain(
            'workspace::window::first_frame::the_first_frame_after_representative_changes_is_the_settled_one',
        );
        expect(normalMainTests).toContain('workspace::window::first_frame::the_toolbar_knows_the_exact_page_area_at_a_breakpoint');
        for (const fullLayoutTest of LAYOUT_MATRIX_TESTS) {
            expect(normalMainTests).not.toContain(fullLayoutTest);
        }

        // The two heavy early-start tests land on distinct shards.
        const earlyShards = EARLY_START_TESTS.map((testName) =>
            NORMAL_SHARD_IDS.find((shardId) =>
                manifest.lanes[shardId]!.targets.some((t) => t.binaryId === MAIN_BINARY_ID && t.tests.includes(testName)),
            ),
        );
        expect(new Set(earlyShards).size).toBe(EARLY_START_TESTS.length);

        // Only shard-1 carries extra test binaries so shards 2..4 skip downloading extras.
        expect(manifest.lanes['shard-1']!.needsExtras).toBe(true);
        for (const shardId of ['shard-2', 'shard-3', 'shard-4']) {
            expect(manifest.lanes[shardId]!.needsExtras).toBe(false);
        }

        // Time-based LPT keeps estimated wall times balanced rather than equalizing raw counts.
        const estimated = NORMAL_SHARD_IDS.map((id) => manifest.lanes[id]!.estimatedMs);
        expect(Math.max(...estimated) - Math.min(...estimated)).toBeLessThan(30_000);
    });

    it('parses outer libtest output cleanly while ignoring child subprocess test lines', () => {
        const listing = parseTestList('foo::a: test\nfoo::b: test\n2 tests, 0 benchmarks\n');
        expect(listing).toEqual(['foo::a', 'foo::b']);

        const stdout = [
            'running 2 tests',
            'test nested::child_test ... ok',
            'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 50 filtered out; finished in 0.01s',
            'test foo::a ... ok',
            'test foo::b ... ok',
            '',
            'test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 3000 filtered out; finished in 1.23s',
        ].join('\n');
        const parsed = parseLibtestOutput(stdout, ['foo::a', 'foo::b']);
        expect(parsed).toEqual({ passed: ['foo::a', 'foo::b'], failed: [], ignored: [], summaryPassed: 2 });
    });

    it('chunks test names safely below the argv byte limit', () => {
        const chunks = chunkTestArgs(['alpha::one', 'beta::two', 'gamma::three'], 24);
        expect(chunks).toEqual([['alpha::one', 'beta::two'], ['gamma::three']]);
    });

    it('verifies exact-once accounting and fails closed on missing, empty, doubled, unexpected, or SHA-mismatched receipts', () => {
        const manifest = makeSampleManifest();
        const { laneReceipts, roundtripReceipt } = makePassingReceipts(manifest);

        const summary = verifyDesktopReceipts({
            manifest,
            laneReceipts,
            roundtripReceipt,
            expectedHeadSha: manifest.headSha,
            expectedMainSha256: manifest.mainTestSha256,
        });
        expect(summary.uniquePassedCount).toBe(manifest.totalRunnableCount);
        expect(summary.totalIgnoredCount).toBe(1);
        expect(summary.roundtripScenarioCount).toBe(139);

        // Missing lane
        expect(() =>
            verifyDesktopReceipts({
                manifest,
                laneReceipts: laneReceipts.filter((r) => r.laneId !== 'shard-3'),
                roundtripReceipt,
            }),
        ).toThrow('Missing desktop test lane receipt: shard-3');

        // Empty lane
        const withEmpty = structuredClone(laneReceipts);
        withEmpty[0]!.passedTests = [];
        expect(() => verifyDesktopReceipts({ manifest, laneReceipts: withEmpty, roundtripReceipt })).toThrow('empty lane');

        // Missing test
        const withMissing = structuredClone(laneReceipts);
        withMissing[1]!.passedTests = withMissing[1]!.passedTests.slice(1);
        expect(() => verifyDesktopReceipts({ manifest, laneReceipts: withMissing, roundtripReceipt })).toThrow('passed count mismatch');

        // Doubled test across lanes (even if tampered manifest matched counts)
        const withDoubled = structuredClone(laneReceipts);
        withDoubled[1]!.passedTests = [withDoubled[0]!.passedTests[0]!, ...withDoubled[1]!.passedTests.slice(1)];
        expect(() => verifyDesktopReceipts({ manifest, laneReceipts: withDoubled, roundtripReceipt })).toThrow('test set mismatch');

        // Binary SHA mismatch on a test shard
        const wrongShardSha = structuredClone(laneReceipts);
        wrongShardSha[2]!.mainTestSha256 = 'f'.repeat(64);
        expect(() => verifyDesktopReceipts({ manifest, laneReceipts: wrongShardSha, roundtripReceipt })).toThrow(
            'test binary SHA mismatch',
        );

        // Binary SHA mismatch on roundtrip
        expect(() =>
            verifyDesktopReceipts({
                manifest,
                laneReceipts,
                roundtripReceipt: { ...roundtripReceipt, mainTestSha256: 'e'.repeat(64) },
            }),
        ).toThrow('Roundtrip test binary SHA mismatch');

        // Missing roundtrip receipt
        expect(() => verifyDesktopReceipts({ manifest, laneReceipts, roundtripReceipt: null })).toThrow(
            'Missing desktop roundtrip receipt',
        );

        // Failed roundtrip scenario
        expect(() =>
            verifyDesktopReceipts({
                manifest,
                laneReceipts,
                roundtripReceipt: { ...roundtripReceipt, failedCount: 1 },
            }),
        ).toThrow('failed scenario');
    });
});
