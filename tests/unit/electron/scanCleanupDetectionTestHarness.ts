import { copyFile, mkdir, mkdtemp, open, readdir, rename, rm, stat, writeFile } from 'fs/promises';
import { EventEmitter } from 'node:events';
import { tmpdir } from 'os';
import { join } from 'path';
import { vi } from 'vitest';
import type { IScanCleanupDetectionRequest } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { atomicReplace } from '@electron/utils/atomicReplace';
import { createArrayBackedPdfPageSizeStore, type IPdfPageSize } from '@evb/scan-cleanup/core/pdfPageSizes';
import { materializeScanCleanupDetectionRequest } from '@electron/features/scan-cleanup/scanCleanupDetectionDependencies';
import { resolveScanCleanupRasterAdmissionPolicy } from '@electron/features/scan-cleanup/scanCleanupRasterAdmission';
import type {
    IScanCleanupDetectionSubscriber,
    IScanCleanupNativeDependencies,
} from '@electron/features/scan-cleanup/scanCleanupRasterRetentionContracts';
import { configureMainJobBroker, mainJobBroker } from '@electron/resources/jobBroker';
import { readScanCleanupFixtureFile } from '@tests/unit/electron/readScanCleanupFixtureFile';

configureMainJobBroker({
    logicalCpus: 11,
    totalRamBytes: 32 * 1024 ** 3,
    safeMode: false,
    detectedTier: 'high',
    performanceMode: 'auto',
    tier: 'high',
});

export const PNG = Uint8Array.from(
    Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=', 'base64'),
);

export function pngWithDimensions(width: number, height: number) {
    const png = PNG.slice();
    const view = new DataView(png.buffer, png.byteOffset, png.byteLength);
    view.setUint32(16, width);
    view.setUint32(20, height);
    return png;
}

function rasterPixels(width: number, height: number) {
    const pixels = Buffer.alloc(width * height * 3);
    for (let index = 0; index < width * height; index += 1) {
        pixels[index * 3] = index % 251;
        pixels[index * 3 + 1] = (index * 7) % 253;
        pixels[index * 3 + 2] = ((index * 13) % 257) % 256;
    }
    return pixels;
}

export function ppmWithDimensions(width: number, height: number) {
    return Buffer.concat([Buffer.from(`P6\n${width} ${height}\n255\n`, 'ascii'), rasterPixels(width, height)]);
}

export const detectionRequest: IScanCleanupDetectionRequest = {
    ownerId: 'preview-owner',
    documentRevision: 'revision-1',
    sourcePdfPath: '/document.pdf',
    options: {
        preserveOriginalQuality: false,
        layoutMode: 'auto',
        outputMode: 'bw',
        readingOrder: 'ltr',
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
        despeckle: true,
        skipBlankPages: false,
        pageOverrides: {},
    },
};

export function sender(id = 1) {
    return {
        id,
        isDestroyed: () => false,
        send: vi.fn(),
        on: vi.fn(),
        once: vi.fn(),
        removeListener: vi.fn(),
    } satisfies IScanCleanupDetectionSubscriber;
}

class LifecycleSender extends EventEmitter {
    readonly id: number;
    destroyed = false;
    readonly isDestroyed = () => this.destroyed;
    readonly send = vi.fn();

    constructor(id: number) {
        super();
        this.id = id;
    }
}

function isScanCleanupDetectionSubscriber(candidate: LifecycleSender): candidate is LifecycleSender & IScanCleanupDetectionSubscriber {
    return (
        typeof candidate.id === 'number' &&
        typeof candidate.isDestroyed === 'function' &&
        typeof candidate.send === 'function' &&
        typeof candidate.on === 'function' &&
        typeof candidate.once === 'function' &&
        typeof candidate.removeListener === 'function'
    );
}

export function lifecycleSender(id = 100): LifecycleSender & IScanCleanupDetectionSubscriber {
    const created = new LifecycleSender(id);
    if (!isScanCleanupDetectionSubscriber(created)) {
        throw new Error('test lifecycle sender is incomplete');
    }
    return created;
}

export const DOCUMENT_PAGE_SIZES = [1, 2, 3].map((pageNumber) => ({
    pageNumber,
    xPoints: 0,
    yPoints: 0,
    widthPoints: 612,
    heightPoints: 792,
    rotation: 0,
}));

export const documentPrior = {
    dominantLayout: 'two-page-spread' as const,
    cutterRatioMedian: 0.5,
    clusterDims: {
        widthPx: 1,
        heightPx: 1,
    },
    agreementStrength: 0.8,
};

export function createScanCleanupPageRasterSource(input: {
    detected?: boolean;
    pages?: Iterable<number>;
    sourceDpiByPage?: ReadonlyMap<number, number>;
    bilevelLayerPages?: Iterable<number>;
    dominantBilevelLayerPages?: Iterable<number>;
    backgroundDpiByPage?: ReadonlyMap<number, number>;
    documentDpi?: number | null;
}) {
    const pageNumbers = new Set([
        ...(input.pages ?? []),
        ...(input.sourceDpiByPage?.keys() ?? []),
        ...(input.backgroundDpiByPage?.keys() ?? []),
    ]);
    const bilevelLayerPages = new Set(input.bilevelLayerPages ?? []);
    const dominantBilevelLayerPages = new Set(input.dominantBilevelLayerPages ?? []);
    const rasters = new Map<
        number,
        {
            dpi: number;
            width: number;
            height: number;
            hasBilevelLayer?: boolean;
            hasDominantBilevelLayer?: boolean;
            backgroundDpi?: number;
        }
    >();
    for (const pageNumber of pageNumbers) {
        const backgroundDpi = input.backgroundDpiByPage?.get(pageNumber);
        rasters.set(pageNumber, {
            dpi: input.sourceDpiByPage?.get(pageNumber) ?? input.documentDpi ?? 150,
            width: 1_000,
            height: 1_400,
            ...(bilevelLayerPages.has(pageNumber) ? { hasBilevelLayer: true } : {}),
            ...(dominantBilevelLayerPages.has(pageNumber) ? { hasDominantBilevelLayer: true } : {}),
            ...(backgroundDpi === undefined ? {} : { backgroundDpi }),
        });
    }
    return {
        detected: input.detected ?? pageNumbers.size > 0,
        documentDpi: input.documentDpi ?? null,
        getPageRaster: (pageNumber: number) => rasters.get(pageNumber),
    };
}

type TScanCleanupDetectionFixtureDependencies = IScanCleanupNativeDependencies & {
    getPageSizes?: (pdfPath: string, options: Parameters<IScanCleanupNativeDependencies['getPageSizeStore']>[1]) => Promise<IPdfPageSize[]>;
};

type TScanCleanupDetectionDependenciesOverride = Partial<TScanCleanupDetectionFixtureDependencies> & {
    fileSystem?: Partial<NonNullable<IScanCleanupNativeDependencies['fileSystem']>>;
};

export async function createScanCleanupDetectionTestContext(
    directories: string[],
    overrides: TScanCleanupDetectionDependenciesOverride = {},
) {
    const dir = await mkdtemp(join(tmpdir(), 'scan-cleanup-detection-test-'));
    directories.push(dir);
    return {
        dir,
        deps: createScanCleanupDetectionTestDependencies(dir, overrides),
    };
}

export function createScanCleanupDetectionTestDependencies(
    dir: string,
    overrides: TScanCleanupDetectionDependenciesOverride = {},
): TScanCleanupDetectionFixtureDependencies {
    const fileSystem = {
        copyFile,
        mkdir,
        mkdtemp,
        open,
        readFile: readScanCleanupFixtureFile,
        readdir,
        rename,
        rm,
        stat,
        writeFile,
    } satisfies NonNullable<IScanCleanupNativeDependencies['fileSystem']>;
    const base: TScanCleanupDetectionFixtureDependencies = {
        fileSystem,
        getAvailableScratchBytes: async () => Number.MAX_SAFE_INTEGER,
        resolveRasterAdmissionPolicy: (options) => resolveScanCleanupRasterAdmissionPolicy(mainJobBroker.getSnapshot().capacity, options),
        runWithDetectionLease: (_ownerId, _signal, _policy, _options, work) => work(),
        getSourceStatIdentity: async () => 'fixture-source',
        getPageCount: vi.fn(async () => 3),
        getPageSizes: vi.fn(async () => DOCUMENT_PAGE_SIZES),
        getPageSizeStore: vi.fn(async () => createArrayBackedPdfPageSizeStore(DOCUMENT_PAGE_SIZES)),
        publishRaster: atomicReplace,
        renderPage: vi.fn(async (_paths, _log, _page, _source, outputPath) => {
            await writeFile(`${outputPath.replace(/\.png$/u, '')}.png`, PNG);
        }),
        renderPagePpm: vi.fn(async (_paths, _log, _page, _source, outputPath, _dpi, _env, _signal, crop) => {
            await writeFile(`${outputPath.replace(/\.ppm$/u, '')}.ppm`, ppmWithDimensions(crop?.width ?? 1, crop?.height ?? 1));
        }),
        runSidecar: vi.fn(async () => undefined),
        resolveBinary: () => '/cleanup',
        resolvePageOpsBinary: () => '/page-ops',
        getTempDir: () => dir,
        mainJobScratch: {
            using: async (_prefix, run) => {
                const scratch = await mkdtemp(join(dir, 'scan-cleanup-detection-'));
                try {
                    return await run(scratch);
                } finally {
                    await rm(scratch, {
                        force: true,
                        recursive: true,
                    });
                }
            },
        },
        nativeAllowedPathRoot: dir,
        open,
        stat,
        readFile: readScanCleanupFixtureFile,
        getPdftoppmBinary: () => '/pdftoppm',
        materializeWorkingCopy: vi.fn(async (sourcePdfPath) => ({
            logicalRef: sourcePdfPath,
            physicalWorkingCopyPath: sourcePdfPath,
            sourceFingerprint: '',
        })),
        materializeRequest: materializeScanCleanupDetectionRequest,
    };
    const { fileSystem: fileSystemOverride, ...dependencyOverrides } = overrides;
    const dependencies: TScanCleanupDetectionFixtureDependencies = {
        ...base,
        ...dependencyOverrides,
        ...(fileSystemOverride === undefined
            ? {}
            : {
                  fileSystem: {
                      ...fileSystem,
                      ...fileSystemOverride,
                  },
              }),
    };
    const defaultGetPageSizes = base.getPageSizes;
    const defaultGetPageCount = base.getPageCount;
    if (overrides.getPageSizeStore === undefined) {
        dependencies.getPageSizeStore = vi.fn(async (pdfPath, options) => {
            const pageSizes =
                dependencies.getPageSizes !== defaultGetPageSizes
                    ? await dependencies.getPageSizes!(pdfPath, options)
                    : Array.from(
                          {
                              length:
                                  dependencies.getPageCount === defaultGetPageCount
                                      ? DOCUMENT_PAGE_SIZES.length
                                      : await dependencies.getPageCount(pdfPath, { signal: options.signal }),
                          },
                          (_, index) => ({
                              ...DOCUMENT_PAGE_SIZES[Math.min(index, DOCUMENT_PAGE_SIZES.length - 1)]!,
                              pageNumber: index + 1,
                          }),
                      );
            return createArrayBackedPdfPageSizeStore(pageSizes);
        });
    }
    return dependencies;
}
