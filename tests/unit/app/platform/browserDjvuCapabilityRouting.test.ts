import {beforeEach, describe, expect, it, vi} from 'vitest';
import {requireDocumentRef} from '@contracts/documentRef';
import type {IDjvuOpenResult} from '@contracts/electronApiDjvu';
import {requireRequestId} from '@contracts/shared';
import {createElectronPlatformApiFixture} from '@tests/helpers/createElectronPlatformApiFixture';

const mocks = vi.hoisted(() => ({
    createWorker: vi.fn(),
    getPageSizes: vi.fn(),
    readFile: vi.fn(),
    readFileRange: vi.fn(),
    releaseViewingWorker: vi.fn(() => false),
    retainViewingWorker: vi.fn(),
    statFile: vi.fn(),
}));

vi.mock('@app/platform/browser-api/createDjvuWorkerFromPath', () => ({
    createDjvuWorkerFromPath: mocks.createWorker,
    getDjvuWorkerPageSizes: mocks.getPageSizes,
    releaseBrowserDjvuViewingWorker: mocks.releaseViewingWorker,
    retainBrowserDjvuViewingWorker: mocks.retainViewingWorker,
}));

const {browserDjvuCapability} = await import('@app/platform/browser-api/browserDjvuCapability');
const {assertBrowserDjvuRasterDimensions, toBrowserDjvuDecodeError} =
    await import('@app/platform/browser-api/assertBrowserDjvuRasterDimensions');

function openForViewing(djvuPath: string) {
    return new Promise<IDjvuOpenResult>((resolve) => {
        const stop = browserDjvuCapability.onOpenComplete((result) => {
            stop();
            resolve(result);
        });
        void browserDjvuCapability.startOpenForViewing(requireDocumentRef(djvuPath), requireRequestId('djvu-open-test'));
    });
}

describe('browserDjvuCapability routing', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        const electronApi = createElectronPlatformApiFixture({
            documentFiles: {
                readFile: mocks.readFile,
                readFileRange: mocks.readFileRange,
                statFile: mocks.statFile,
            },
        });
        Reflect.deleteProperty(electronApi.djvu, 'getInfo');
        vi.stubGlobal('window', {electronAPI: electronApi});
        mocks.createWorker.mockRejectedValue(new Error('browser DjVu worker must not be created'));
        mocks.getPageSizes.mockResolvedValue([
            {
                dpi: 300,
                height: 200,
                width: 100,
            },
        ]);
    });

    it('refuses an absolute path without a native bridge before worker or file access', async () => {
        await expect(browserDjvuCapability.getPageSizes(requireDocumentRef('/tmp/native.djvu'))).rejects.toMatchObject({
            code: 'native-unavailable',
            name: 'PdfCombineCapabilityError',
            operation: 'djvu-page-sizes',
        });

        expect(mocks.createWorker).not.toHaveBeenCalled();
        expect(mocks.statFile).not.toHaveBeenCalled();
        expect(mocks.readFile).not.toHaveBeenCalled();
        expect(mocks.readFileRange).not.toHaveBeenCalled();
    });

    it('keeps browser document references on the browser worker route', async () => {
        mocks.createWorker.mockResolvedValue({terminate: vi.fn()});

        await expect(browserDjvuCapability.getPageSizes(requireDocumentRef('browser://documents/book.djvu'))).resolves.toEqual([
            {
                dpi: 300,
                height: 200,
                width: 100,
            },
        ]);

        expect(mocks.createWorker).toHaveBeenCalledWith('browser://documents/book.djvu');
    });

    it('admits pages by validity first and then by what the decoder and canvas can hold', () => {
        // 80 million pixels: refused by the former 45-megapixel browser budget.
        expect(() => assertBrowserDjvuRasterDimensions(10_000, 8001)).not.toThrow();
        // An edge DjVu.js reads as a negative INFO size; its worker reads it unsigned.
        expect(() => assertBrowserDjvuRasterDimensions(33_000, 64)).not.toThrow();
        for (const [width, height, code] of [
            [0, 100, 'invalid-djvu'],
            [100, Number.NaN, 'invalid-djvu'],
            [1.5, 100, 'invalid-djvu'],
        ] as const) {
            expect(() => assertBrowserDjvuRasterDimensions(width, height, 'DjVu page 1')).toThrow(
                expect.objectContaining({errorEnvelope: expect.objectContaining({code})}),
            );
        }
    });

    it('refuses a full-resolution raster the browser canvas cannot allocate', () => {
        // Chromium's measured canvas area limit: 268,435,456 pixels.
        class AreaLimitedCanvas {
            public constructor(
                public width: number,
                public height: number,
            ) {}
            getContext() {
                const drawable = this.width * this.height <= 268_435_456;
                return {
                    fillStyle: '',
                    fillRect() {},
                    getImageData: () => ({data: new Uint8ClampedArray([0, 0, 0, drawable ? 255 : 0])}),
                };
            }
        }
        vi.stubGlobal('OffscreenCanvas', AreaLimitedCanvas);
        expect(() => assertBrowserDjvuRasterDimensions(16_384, 16_384, 'DjVu page 1')).not.toThrow();
        expect(() => assertBrowserDjvuRasterDimensions(20_000, 14_000, 'DjVu page 1')).toThrow(
            expect.objectContaining({
                errorEnvelope: expect.objectContaining({
                    code: 'djvu-raster-limit',
                    message: expect.stringContaining('largest canvas'),
                }),
            }),
        );
    });

    it('reports the typed reason for a refused open of a browser document', async () => {
        const worker = {terminate: vi.fn()};
        mocks.createWorker.mockResolvedValue(worker);
        mocks.retainViewingWorker.mockResolvedValue(worker);
        mocks.statFile.mockResolvedValue({size: 1});
        mocks.getPageSizes.mockResolvedValue([]);

        await expect(openForViewing('browser://documents/empty.djvu')).resolves.toMatchObject({
            success: false,
            error: 'DjVu document has no pages',
            errorEnvelope: {code: 'invalid-djvu'},
        });

        const limitError = toBrowserDjvuDecodeError(
            {
                name: 'RangeError',
                message: 'Array buffer allocation failed',
            },
            40_000,
            40_000,
            'DjVu page 1',
        );
        mocks.getPageSizes.mockRejectedValueOnce(limitError);
        await expect(openForViewing('browser://documents/huge.djvu')).resolves.toMatchObject({
            success: false,
            error: expect.stringContaining('40000x40000'),
            errorEnvelope: {code: 'djvu-raster-limit'},
        });

        // An unexplained worker failure is not presented as damage.
        mocks.getPageSizes.mockRejectedValueOnce(new Error('worker crashed'));
        const unexplained = await openForViewing('browser://documents/crash.djvu');
        expect(unexplained).toMatchObject({
            success: false,
            error: 'worker crashed',
        });
        expect(unexplained).not.toHaveProperty('errorEnvelope');
    });

    it('keeps a memory-only DjVu source readable when releasing a viewing worker', async () => {
        const {browserDocumentStore} = await import('@app/platform/browserDocumentStore');
        const {createMemoryStorePort} = await import('@app/platform/browser/browserStorePort');
        const {browserPublication} = await import('@app/platform/browser/browserPublication');
        const memory = {port: createMemoryStorePort(), publication: browserPublication};
        const storesSpy = vi.spyOn(browserDocumentStore, 'stores').mockResolvedValue({durable: null, memory});
        const removeRecentSpy = vi.spyOn(browserDocumentStore, 'removeRecentFile').mockResolvedValue(false);
        try {
            const bytes = Uint8Array.of(0x41, 0x54, 0x26, 0x54, 0x46, 0x4f, 0x52, 0x4d);
            const djvuRef = await browserDocumentStore.registerFile(new File([bytes], 'book.djvu', {type: 'image/vnd.djvu'}), {
                kind: 'source',
                saveKind: 'generic',
            });
            // Unmounting an inactive DjVu tab under Aggressive tab memory tears down its worker
            // without deleting the source bytes, so switching back can reopen the document.
            await browserDjvuCapability.releaseViewingPath(djvuRef);
            expect(mocks.releaseViewingWorker).toHaveBeenCalledWith(djvuRef);
            await expect(browserDocumentStore.read(djvuRef)).resolves.toEqual(bytes);
            expect(await memory.port.list('documents')).toHaveLength(1);

            // Actual document close cleans up the memory-only source through browserDocumentStore.
            await browserDocumentStore.cleanupDetachedDocument(djvuRef);
            expect(await browserDocumentStore.exists(djvuRef)).toBe(false);
            expect(await memory.port.list('documents')).toEqual([]);
        } finally {
            removeRecentSpy.mockRestore();
            storesSpy.mockRestore();
        }
    });
});
