import {decodeNativeScanCleanupPageMetadata} from '@contracts/scan-cleanup/nativeArtifactCodecs';
import {scanCleanupSourceGeometry, railKnots} from '@tests/helpers/scanCleanupGeometryFixture';
import {buildScanCleanupConversionProvenanceStamp} from '@evb/scan-cleanup/core/coordinateScanCleanupConversion';
import {digestScanCleanupSourceCleanupGeometry} from '@evb/scan-cleanup/core/provenanceStamp';
import {createHash} from 'node:crypto';
import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, describe, expect, it, vi} from 'vitest';
import type {IScanCleanupOptions} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {createScanCleanupPageOverride} from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import type {TScanCleanupStampBuildIds} from '@evb/scan-cleanup/core/index';
import {
    SCAN_CLEANUP_CORE_BUILD_ID,
    SCAN_CLEANUP_STAMP_SCHEMA_ID,
    SCAN_CLEANUP_STAMP_SCHEMA_ID_V1,
    SCAN_CLEANUP_STAMP_SCHEMA_VERSION,
    SCAN_CLEANUP_STAMP_SCHEMA_VERSION_V1,
    ScanCleanupPageScopeError,
    buildScanCleanupPagePlanDigest,
    buildScanCleanupProvenanceStamp,
    buildScanCleanupStampBuildIds,
    hashScanCleanupNativeBinarySha256s,
    canonicalScanCleanupJson,
    decodeScanCleanupProvenanceStampHex,
    encodeScanCleanupProvenanceStampHex,
    materializeScanCleanupStampOptions,
    sha256ScanCleanupFile,
    resolveEffectiveScanCleanupOptions,
    resolveScanCleanupPageScope,
    verifyScanCleanupProvenanceStampHex,
} from '@evb/scan-cleanup/core/index';

const FROZEN_V1_STAMP_HEX =
    '7b226275696c64496473223a7b22617373656d626c65724261636b656e64223a22736f757263652d707265736572766564222c22636f72654275696c644964223a226576622d7669657765722d7363616e2d636c65616e75702d636f72652d7631222c22636f7265536368656d614964223a2275726e3a6576623a7363616e2d636c65616e75703a7374616d703a7631222c226e617469766542696e61727953686132353673223a7b227363616e436c65616e7570223a2262626262626262626262626262626262626262626262626262626262626262626262626262626262626262626262626262626262626262626262626262626262227d2c227472616e73706f72744d6f6465223a22736f757263652d707265736572766564227d2c226566666563746976654f7074696f6e73223a7b22706572536f7572636550616765223a5b7b226f7074696f6e73223a7b226175746f6d61746963436f6e74656e74426f786573223a7b7d2c226175746f6d61746963536b657744656772656573223a7b7d2c226175746f6d6174696353706c6974223a6e756c6c2c2262696e6172697a6174696f6e223a226175746f222c2263726f70436f6e74656e74223a747275652c226465737065636b6c65223a747275652c226465737065636b6c654c6576656c223a226e6f726d616c222c22647069223a3330302c226578636c75646564223a66616c73652c226578706572696d656e74616c223a7b226175746f446577617270223a66616c73652c226175746f4465776172704465707468223a6e756c6c7d2c226c61796f7574223a226175746f222c226c61796f75744d6f6465223a226175746f222c226d616e75616c436f6e74656e74426f786573223a7b7d2c226d616e75616c536b657744656772656573223a6e756c6c2c226d616e75616c53706c6974223a6e756c6c2c226d616e75616c5a6f6e6573223a7b2266696c6c223a5b5d2c2270696374757265223a5b5d7d2c226d617267696e73223a7b22626f74746f6d4d6d223a352c226c6566744d6d223a352c2272696768744d6d223a352c22746f704d6d223a357d2c226d617463685061676553697a65223a747275652c226d617844696d656e73696f6e5078223a34303030302c226d6178506978656c73223a3136303030303030302c226e6f726d616c697a65496c6c756d696e6174696f6e223a747275652c226f63724d6f6465223a66616c73652c226f75747075744d6f6465223a226175746f222c2270616765416c69676e6d656e74223a22746f702d63656e746572222c22706c6163656d656e744f7665727269646573223a7b7d2c22707265666572536f6674416c706861466f726567726f756e64223a6e756c6c2c2270726573657276654f726967696e616c5175616c697479223a66616c73652c227175616c69747950617468223a22726173746572222c2272656164696e674f72646572223a226c7472222c2272656e64657243726f70223a6e756c6c2c2272657175657374656452656e646572447069223a3330302c227265736f6c76656454657874546f6e65446961676e6f7374696373223a6e756c6c2c22726f746174696f6e44656772656573223a302c22736b6970426c616e6b5061676573223a66616c73652c22736f757263654261636b67726f756e64447069223a6e756c6c2c22736f75726365447069223a3330302c22736f7572636548617342696c6576656c4c61796572223a66616c73652c22746869636b6e657373223a307d2c22736f7572636550616765223a317d5d7d2c226f75747075744d617070696e6773223a5b7b22626c616e6b223a66616c73652c226578636c75646564223a66616c73652c2268616c66223a2266756c6c222c226f75747075744f7264696e616c223a312c22726f746174696f6e44656772656573223a302c22736f7572636550616765223a317d5d2c2270616765506c616e44696765737473223a5b7b2265766964656e6365536861323536223a2234343133366661333535623336373861313134366164313666376538363439653934666234666332316665373765383331306330363066363163616166663861222c22706c616e536861323536223a2262383864343432623434383534313163303437356139386530313437343438393436343833396231326336313966646331356364366430313666313735303233222c22736f7572636550616765223a317d5d2c227265736f6c766564506c616e536861323536223a2234393138366561633563373231323964393032393936383565636335383863633731326435666636636162356636373936393862393264336465613665353462222c22736368656d6156657273696f6e223a312c22736f75726365536861323536223a2261616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161616161227d';

const options: IScanCleanupOptions = {
    preserveOriginalQuality: false,
    layoutMode: 'auto',
    outputMode: 'auto',
    binarization: 'auto',
    normalizeIllumination: true,
    thickness: 0,
    crop: true,
    matchPageSize: true,
    pageAlignment: 'top-center',
    marginsMm: {
        leftMm: 5,
        topMm: 5,
        rightMm: 5,
        bottomMm: 5,
    },
    despeckleLevel: 'normal',
    autoDewarp: false,
    readingOrder: 'ltr',
    skipBlankPages: false,
    pageOverrides: {},
};

const temporaryDirectories: string[] = [];

function effectiveOptions(pageNumber: number) {
    const resolved = resolveEffectiveScanCleanupOptions({
        options,
        pageOverride: createScanCleanupPageOverride(),
        dpi: 300,
        qualityPath: 'raster',
    });
    return {
        sourcePage: pageNumber,
        options: materializeScanCleanupStampOptions({
            nativeOptions: resolved,
            options,
            qualityPath: 'raster',
        }),
    };
}

function buildFixtureBuildIds(gitSha?: string): TScanCleanupStampBuildIds {
    if (gitSha === undefined) {
        return {
            coreSchemaId: SCAN_CLEANUP_STAMP_SCHEMA_ID_V1,
            coreBuildId: SCAN_CLEANUP_CORE_BUILD_ID,
            nativeBinarySha256s: {scanCleanup: 'b'.repeat(64)},
            assemblerBackend: 'source-preserved',
            transportMode: 'source-preserved',
        };
    }
    return {
        coreSchemaId: SCAN_CLEANUP_STAMP_SCHEMA_ID,
        coreBuildId: SCAN_CLEANUP_CORE_BUILD_ID,
        nativeBinarySha256s: {scanCleanup: 'b'.repeat(64)},
        assemblerBackend: 'source-preserved',
        transportMode: 'source-preserved',
        gitSha,
    };
}

function buildSinglePageStamp(gitSha?: string) {
    const record = effectiveOptions(1);
    return buildScanCleanupProvenanceStamp({
        sourceSha256: 'a'.repeat(64),
        effectiveOptions: [record],
        outputMappings: [
            {
                sourcePage: 1,
                half: 'full',
                outputOrdinal: 1,
                rotationDegrees: 0,
                excluded: false,
                blank: false,
            },
        ],
        pagePlanDigests: [buildScanCleanupPagePlanDigest(1, record.options, {})],
        buildIds: buildFixtureBuildIds(gitSha),
    });
}

describe('scan-cleanup provenance stamp contract', () => {
    afterEach(() => {
        vi.unstubAllEnvs();
    });

    afterEach(async () => {
        await Promise.all(
            temporaryDirectories.splice(0).map((path) =>
                rm(path, {
                    force: true,
                    recursive: true,
                }),
            ),
        );
    });

    it('preserves the SHA-256 digest while hashing a multi-chunk source stream', async () => {
        const directory = await mkdtemp(join(tmpdir(), 'scan-cleanup-provenance-test-'));
        temporaryDirectories.push(directory);
        const source = join(directory, 'source.pdf');
        const bytes = Buffer.concat([Buffer.alloc(256 * 1024, 0x61), Buffer.alloc(256 * 1024, 0x62), Buffer.alloc(256 * 1024, 0x63)]);
        await writeFile(source, bytes);

        const expected = createHash('sha256').update(bytes).digest('hex');
        await expect(sha256ScanCleanupFile(source)).resolves.toBe(expected);
    });

    it('canonicalizes sorted-key JSON and materializes stripped defaults', () => {
        expect(
            canonicalScanCleanupJson({
                z: 1,
                a: {
                    d: 2,
                    c: 3,
                },
            }),
        ).toBe('{"a":{"c":3,"d":2},"z":1}');
        expect(effectiveOptions(1).options).toMatchObject({
            sourceBackgroundDpi: null,
            renderCrop: null,
            despeckle: true,
            despeckleLevel: 'normal',
            manualZones: {
                picture: [],
                fill: [],
            },
            experimental: {
                autoDewarp: false,
                autoDewarpDepth: null,
            },
        });
    });

    it('round-trips the schema payload and verifies its source and plan', () => {
        const perSourcePage = [effectiveOptions(1), effectiveOptions(2)];
        const outputMappings = [
            {
                sourcePage: 1,
                half: 'full' as const,
                outputOrdinal: 1,
                rotationDegrees: 0 as const,
                excluded: false,
                blank: false,
            },
            {
                sourcePage: 2,
                half: 'full' as const,
                outputOrdinal: null,
                rotationDegrees: 0 as const,
                excluded: true,
                blank: false,
            },
        ];
        const stamp = buildScanCleanupProvenanceStamp({
            sourceSha256: 'a'.repeat(64),
            effectiveOptions: perSourcePage,
            outputMappings,
            pagePlanDigests: perSourcePage.map((record) =>
                buildScanCleanupPagePlanDigest(record.sourcePage, record.options, {sourcePage: record.sourcePage}),
            ),
            buildIds: buildFixtureBuildIds(),
        });
        const hex = encodeScanCleanupProvenanceStampHex(stamp);
        expect(stamp.schemaVersion).toBe(SCAN_CLEANUP_STAMP_SCHEMA_VERSION_V1);
        expect(stamp.buildIds.coreSchemaId).toBe(SCAN_CLEANUP_STAMP_SCHEMA_ID_V1);
        expect(stamp.buildIds).not.toHaveProperty('gitSha');
        expect(hex).toMatch(/^[0-9a-f]+$/u);
        expect(decodeScanCleanupProvenanceStampHex(hex)).toEqual(stamp);
        expect(verifyScanCleanupProvenanceStampHex(hex, {expectedSourceSha256: 'a'.repeat(64)})).toMatchObject({status: 'valid'});
        expect(verifyScanCleanupProvenanceStampHex(hex, {expectedSourceSha256: 'c'.repeat(64)})).toMatchObject({status: 'invalid'});
        expect(verifyScanCleanupProvenanceStampHex(null)).toMatchObject({status: 'unstamped'});
        expect(() => decodeScanCleanupProvenanceStampHex(hex.toUpperCase())).toThrow('lowercase hexadecimal');
    });

    it('accepts a spread that skipped one blank half beside the half it produced', () => {
        const half = (side: 'left' | 'right' | 'full', outputOrdinal: number | null) => ({
            sourcePage: 1,
            half: side,
            outputOrdinal,
            rotationDegrees: 0 as const,
            excluded: false,
            blank: outputOrdinal === null,
        });
        const stampFor = (outputMappings: Array<ReturnType<typeof half>>) => {
            const perSourcePage = [effectiveOptions(1)];
            return () =>
                encodeScanCleanupProvenanceStampHex(
                    buildScanCleanupProvenanceStamp({
                        sourceSha256: 'a'.repeat(64),
                        effectiveOptions: perSourcePage,
                        outputMappings,
                        pagePlanDigests: perSourcePage.map((record) =>
                            buildScanCleanupPagePlanDigest(record.sourcePage, record.options, {sourcePage: record.sourcePage}),
                        ),
                        buildIds: buildFixtureBuildIds(),
                    }),
                );
        };

        for (const mappings of [
            [half('left', 1), half('right', null)],
            [half('left', null), half('right', 1)],
        ]) {
            expect(verifyScanCleanupProvenanceStampHex(stampFor(mappings)())).toMatchObject({status: 'valid'});
        }
    });

    it.each(['c'.repeat(40), 'd'.repeat(64)])('round-trips a v2 payload with build git SHA %s', (gitSha) => {
        const stamp = buildSinglePageStamp(gitSha);
        const hex = encodeScanCleanupProvenanceStampHex(stamp);

        expect(stamp.schemaVersion).toBe(SCAN_CLEANUP_STAMP_SCHEMA_VERSION);
        expect(stamp.buildIds.coreSchemaId).toBe(SCAN_CLEANUP_STAMP_SCHEMA_ID);
        expect(decodeScanCleanupProvenanceStampHex(hex)).toEqual(stamp);
        expect(verifyScanCleanupProvenanceStampHex(hex)).toMatchObject({
            status: 'valid',
            payload: {buildIds: {gitSha}},
        });
    });

    it('emits the frozen legacy v1 document byte-for-byte when gitSha is absent', () => {
        const expected = buildSinglePageStamp();
        const encoded = encodeScanCleanupProvenanceStampHex(expected);
        const decoded = decodeScanCleanupProvenanceStampHex(FROZEN_V1_STAMP_HEX);

        expect(encoded).toBe(FROZEN_V1_STAMP_HEX);
        expect(decoded).toEqual(expected);
        expect(verifyScanCleanupProvenanceStampHex(FROZEN_V1_STAMP_HEX)).toMatchObject({status: 'valid'});
        expect(Object.keys(decoded.buildIds).sort()).toEqual([
            'assemblerBackend',
            'coreBuildId',
            'coreSchemaId',
            'nativeBinarySha256s',
            'transportMode',
        ]);
    });

    it('records resolved ink anchors only for the runs that produced them', () => {
        const inkOptions: IScanCleanupOptions = {
            ...options,
            pageAlignment: 'ink',
        };
        const stampOptions = materializeScanCleanupStampOptions({
            nativeOptions: resolveEffectiveScanCleanupOptions({
                options: inkOptions,
                pageOverride: createScanCleanupPageOverride(),
                dpi: 300,
                qualityPath: 'raster',
                placementAnchors: {full: {yNormalized: 0.125}},
            }),
            options: inkOptions,
            qualityPath: 'raster',
        });
        const stamp = buildScanCleanupProvenanceStamp({
            sourceSha256: 'a'.repeat(64),
            effectiveOptions: [
                {
                    sourcePage: 1,
                    options: stampOptions,
                },
            ],
            outputMappings: [
                {
                    sourcePage: 1,
                    half: 'full',
                    outputOrdinal: 1,
                    rotationDegrees: 0,
                    excluded: false,
                    blank: false,
                },
            ],
            pagePlanDigests: [buildScanCleanupPagePlanDigest(1, stampOptions, {})],
            buildIds: buildFixtureBuildIds(),
        });
        const decoded = decodeScanCleanupProvenanceStampHex(encodeScanCleanupProvenanceStampHex(stamp));

        expect(decoded).toEqual(stamp);
        expect(decoded.effectiveOptions.perSourcePage[0]?.options.placementAnchors).toEqual({full: {yNormalized: 0.125}});
        // A run that never resolved an anchor keeps the shape every earlier
        // stamp has, so already-stamped documents still verify.
        expect(buildSinglePageStamp().effectiveOptions.perSourcePage[0]?.options).not.toHaveProperty('placementAnchors');
    });

    it('stamps the render-resolved boundaries and ownership digest, and hashes X and cut changes', () => {
        const leafBoundaries = {leftEndXNormalized: 0.48, rightStartXNormalized: 0.51, certification: 'repaired' as const};
        const planned = scanCleanupSourceGeometry({leafBoundaries, verticalOwnership: []});
        const rendered = scanCleanupSourceGeometry({
            leafBoundaries: {...leafBoundaries, leftEndXNormalized: 0.49},
        });
        const createStamp = (targetOffsetPoints: number, resolvedGeometry = rendered) => {
            const nativeOptions = resolveEffectiveScanCleanupOptions({
                options: {...options, pageAlignment: 'ink'},
                pageOverride: createScanCleanupPageOverride(),
                dpi: 300,
                qualityPath: 'raster',
                observedLayout: 'two-page-spread',
                automaticSplit: {xNormalized: 0.5, rotationDegrees: 0},
                sourceCleanupGeometry: planned,
                placementAnchors: {
                    left: {
                        x: {
                            source: {xNormalized: 0.18, yNormalized: 0.3},
                            targetOffsetPoints,
                            landmark: 'body-left',
                        },
                    },
                },
            });
            return buildScanCleanupConversionProvenanceStamp({
                options,
                pageNumbers: resolveScanCleanupPageScope(undefined, 1),
                qualityPath: 'raster',
                sourceSha256: 'a'.repeat(64),
                nativeOptionsBySource: new Map([[1, nativeOptions]]),
                pageMetadataBySource: new Map([
                    [
                        1,
                        decodeNativeScanCleanupPageMetadata({
                            layoutClassification: 'two-page-spread',
                            layoutConfidence: 1,
                            cutterXPx: 800,
                            rotationDegrees: 0,
                            canvasScope: 'document',
                            excluded: false,
                            blankOutputsSkipped: 0,
                            outputCount: 2,
                            sourceCleanupGeometry: resolvedGeometry,
                        }),
                    ],
                ]),
                outputMappings: buildSinglePageStamp().outputMappings,
                buildIds: buildFixtureBuildIds(),
            });
        };

        const {stampHex, stamp} = createStamp(-75);
        const decoded = decodeScanCleanupProvenanceStampHex(stampHex);
        const geometry = decoded.effectiveOptions.perSourcePage[0]?.options.sourceCleanupGeometry;
        expect(geometry).toEqual(digestScanCleanupSourceCleanupGeometry(rendered));
        expect(JSON.stringify(decoded)).not.toContain(railKnots);
        expect(createStamp(-70).stamp.resolvedPlanSha256).not.toBe(stamp.resolvedPlanSha256);
        expect(createStamp(-75, {...rendered, leafBoundaries}).stamp.resolvedPlanSha256).not.toBe(stamp.resolvedPlanSha256);
    });

    it('keeps the resolved plan digest identical with and without gitSha', () => {
        const v1Stamp = buildSinglePageStamp();
        const v2Stamp = buildSinglePageStamp('c'.repeat(40));

        expect(v2Stamp.resolvedPlanSha256).toBe(v1Stamp.resolvedPlanSha256);
    });

    it('rejects a stamp read back with a wrong schema pairing or altered content', () => {
        const v2Stamp = buildSinglePageStamp('c'.repeat(40));
        const decode = (stamp: unknown) => () =>
            decodeScanCleanupProvenanceStampHex(encodeScanCleanupProvenanceStampHex(stamp as typeof v2Stamp));
        expect(decode(v2Stamp)).not.toThrow();
        expect(
            decode({
                ...v2Stamp,
                buildIds: {
                    ...v2Stamp.buildIds,
                    coreSchemaId: SCAN_CLEANUP_STAMP_SCHEMA_ID_V1,
                },
            }),
        ).toThrow();
        expect(
            decode({
                ...v2Stamp,
                buildIds: {
                    ...v2Stamp.buildIds,
                    gitSha: 'A'.repeat(40),
                },
            }),
        ).toThrow();
        expect(
            decode({
                ...v2Stamp,
                unsupported: true,
            }),
        ).toThrow();
        expect(
            decode({
                ...v2Stamp,
                outputMappings: [
                    {
                        ...v2Stamp.outputMappings[0]!,
                        outputOrdinal: 2,
                    },
                ],
            }),
        ).toThrow('resolved plan digest does not match the stamp payload');
    });

    it.each([undefined, 'invalid', `  ${'AB'.repeat(20)}\n`, 'b'.repeat(64)])(
        'cannot spoof the dedicated build-time git SHA through process.env with %s',
        async (embedded) => {
            vi.stubEnv('EVB_BUILD_GIT_SHA', embedded);
            const buildIds = await buildScanCleanupStampBuildIds({
                paths: {
                    qpdfBinary: 'unused',
                    pdftoppmBinary: 'unused',
                    scanCleanupBinary: '__scan_cleanup_cli_test__',
                    pdfImageCombineBinary: '__scan_cleanup_cli_test__',
                    tempDir: 'unused',
                },
                assemblerBackend: 'source-preserved',
                transportMode: 'source-preserved',
            });

            expect(buildIds).not.toHaveProperty('gitSha');
            expect(buildIds.coreSchemaId).toBe(SCAN_CLEANUP_STAMP_SCHEMA_ID_V1);
        },
    );

    it('lets each bounded child stamp its selected backend while reusing native digests', async () => {
        const hashNativeBinary = vi.fn(async () => 'a'.repeat(64));
        const paths = {
            qpdfBinary: 'unused',
            pdftoppmBinary: 'unused',
            scanCleanupBinary: '/scan-cleanup',
            pdfImageCombineBinary: '/pdf-image-combine',
            pdfPageOpsBinary: '/pdf-page-ops',
            tempDir: 'unused',
        };
        const nativeBinarySha256s = await hashScanCleanupNativeBinarySha256s({
            paths,
            hashNativeBinary,
        });
        const rasterChildBuildIds = await buildScanCleanupStampBuildIds({
            paths,
            assemblerBackend: 'native-pdf-image-combine',
            transportMode: 'file-ppm',
            hashNativeBinary,
            reusableNativeBinarySha256s: nativeBinarySha256s,
        });
        const losslessChildBuildIds = await buildScanCleanupStampBuildIds({
            paths,
            assemblerBackend: 'native-pdf-page-ops',
            transportMode: 'source-preserved',
            hashNativeBinary,
            reusableNativeBinarySha256s: nativeBinarySha256s,
        });

        expect(hashNativeBinary).toHaveBeenCalledTimes(3);
        expect(losslessChildBuildIds.nativeBinarySha256s).toEqual(rasterChildBuildIds.nativeBinarySha256s);
        expect(rasterChildBuildIds.assemblerBackend).toBe('native-pdf-image-combine');
        expect(rasterChildBuildIds.transportMode).toBe('file-ppm');
        expect(losslessChildBuildIds.assemblerBackend).toBe('native-pdf-page-ops');
        expect(losslessChildBuildIds.transportMode).toBe('source-preserved');

        const hostWasmBuildIds = await buildScanCleanupStampBuildIds({
            paths: {
                ...paths,
                pdfImageCombineBinary: '/wasm/evb-pdf-image-combine-host.wasm',
            },
            assemblerBackend: 'host-wasm-pdf-image-combine',
            transportMode: 'file-ppm',
            hashNativeBinary,
            reusableNativeBinarySha256s: nativeBinarySha256s,
        });
        expect(hostWasmBuildIds.assemblerBackend).toBe('host-wasm-pdf-image-combine');
        expect(hostWasmBuildIds.nativeBinarySha256s.pdfImageCombine).toBe('a'.repeat(64));
    });

    it('centralizes page-scope errors', () => {
        expect(resolveScanCleanupPageScope(undefined, 3)).toEqual([1, 2, 3]);
        expect(resolveScanCleanupPageScope([3, 1, 2], 3)).toEqual([1, 2, 3]);
        let error: unknown;
        try {
            resolveScanCleanupPageScope([1, 2, 2], 3);
        } catch (caught) {
            error = caught;
        }
        expect(error).toBeInstanceOf(ScanCleanupPageScopeError);
        expect((error as ScanCleanupPageScopeError).code).toBe('SCAN_CLEANUP_INVALID_PAGE_SCOPE');

        expect(() => resolveScanCleanupPageScope([0], 3)).toThrow(ScanCleanupPageScopeError);
    });

    it('refuses to canonicalize non-finite provenance options', () => {
        const nonFiniteRecord = effectiveOptions(1);
        nonFiniteRecord.options.automaticSkewDegrees = {full: Number.POSITIVE_INFINITY};
        expect(() =>
            buildScanCleanupProvenanceStamp({
                sourceSha256: 'a'.repeat(64),
                effectiveOptions: [nonFiniteRecord],
                outputMappings: [
                    {
                        sourcePage: 1,
                        half: 'full',
                        outputOrdinal: 1,
                        rotationDegrees: 0,
                        excluded: false,
                        blank: false,
                    },
                ],
                pagePlanDigests: [buildScanCleanupPagePlanDigest(1, nonFiniteRecord.options, {})],
                buildIds: buildFixtureBuildIds(),
            }),
        ).toThrow('Cannot canonicalize non-finite number');
    });

    it('preserves first-occurrence option matching on duplicate source pages and validates 5,000 pages linearly', async () => {
        const v = await import('valibot');
        const {SCAN_CLEANUP_PROVENANCE_STAMP_SCHEMA} = await import('@evb/scan-cleanup/core/provenanceStamp');
        const firstRecord = effectiveOptions(1);
        const secondRecord = {
            sourcePage: 1,
            options: {
                ...firstRecord.options,
                dpi: 600,
            },
        };
        const stampMatchingFirst = buildScanCleanupProvenanceStamp({
            sourceSha256: 'a'.repeat(64),
            effectiveOptions: [firstRecord, secondRecord],
            outputMappings: [
                {
                    sourcePage: 1,
                    half: 'full',
                    outputOrdinal: 1,
                    rotationDegrees: 0,
                    excluded: false,
                    blank: false,
                },
            ],
            pagePlanDigests: [buildScanCleanupPagePlanDigest(1, firstRecord.options, {})],
            buildIds: buildFixtureBuildIds(),
        });
        expect(() => v.parse(SCAN_CLEANUP_PROVENANCE_STAMP_SCHEMA, stampMatchingFirst, {abortEarly: true})).not.toThrow();

        const stampMatchingSecondOnly = buildScanCleanupProvenanceStamp({
            sourceSha256: 'a'.repeat(64),
            effectiveOptions: [firstRecord, secondRecord],
            outputMappings: [
                {
                    sourcePage: 1,
                    half: 'full',
                    outputOrdinal: 1,
                    rotationDegrees: 0,
                    excluded: false,
                    blank: false,
                },
            ],
            pagePlanDigests: [buildScanCleanupPagePlanDigest(1, secondRecord.options, {})],
            buildIds: buildFixtureBuildIds(),
        });
        expect(() => v.parse(SCAN_CLEANUP_PROVENANCE_STAMP_SCHEMA, stampMatchingSecondOnly, {abortEarly: true})).toThrow(
            'pagePlanDigests do not match effective options',
        );

        const pageCount = 5_000;
        const baseRecord = effectiveOptions(1);
        const baseDigest = buildScanCleanupPagePlanDigest(1, baseRecord.options, {});
        const perSourcePage = Array.from({length: pageCount}, (_, index) => ({
            sourcePage: index + 1,
            options: baseRecord.options,
        }));
        const outputMappings = perSourcePage.map((record) => ({
            sourcePage: record.sourcePage,
            half: 'full' as const,
            outputOrdinal: record.sourcePage,
            rotationDegrees: 0 as const,
            excluded: false,
            blank: false,
        }));
        const pagePlanDigests = perSourcePage.map((record) => ({
            ...baseDigest,
            sourcePage: record.sourcePage,
        }));
        const largeStamp = buildScanCleanupProvenanceStamp({
            sourceSha256: 'a'.repeat(64),
            effectiveOptions: perSourcePage,
            outputMappings,
            pagePlanDigests,
            buildIds: buildFixtureBuildIds(),
        });

        const startedAt = performance.now();
        expect(() => v.parse(SCAN_CLEANUP_PROVENANCE_STAMP_SCHEMA, largeStamp, {abortEarly: true})).not.toThrow();
        expect(performance.now() - startedAt).toBeLessThan(2_000);
    });
});
