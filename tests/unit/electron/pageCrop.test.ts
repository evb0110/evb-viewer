import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import type * as TViMockJobBroker from '@electron/resources/jobBroker';
import { mkdtemp, readFile, rm, writeFile } from 'fs/promises';
import { tmpdir } from 'os';
import { join } from 'path';
import { PDFDocument, PDFName } from 'pdf-lib';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';

const mocks = vi.hoisted(() => ({
    broker: null as InstanceType<typeof TViMockJobBroker.JobBroker> | null,
    nativePageOpsPath: null as string | null,
    readFileCount: 0,
    runDesktopPageOpsWasm: vi.fn(),
}));

vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: vi.fn(),
        info: vi.fn(),
        warn: vi.fn(),
        error: vi.fn(),
    }),
}));
vi.mock('@electron/resources/jobBroker', async (importOriginal) => {
    const actual = await importOriginal<typeof TViMockJobBroker>();
    return {
        ...actual,
        mainJobBroker: new Proxy({} as TViMockJobBroker.JobBroker, {
            get(_target, property, receiver) {
                const broker = mocks.broker;
                if (!broker) {
                    throw new Error('JobBroker mock was accessed before beforeEach');
                }
                const value = Reflect.get(broker, property, receiver);
                return typeof value === 'function' ? value.bind(broker) : value;
            },
        }),
    };
});
vi.mock('fs/promises', async () => {
    const actual = (await vi.importActual('fs/promises')) as {
        [key: string]: unknown;
        readFile: typeof readFile;
    };
    return {
        ...actual,
        readFile: (...args: Parameters<typeof actual.readFile>) => {
            mocks.readFileCount += 1;
            return actual.readFile(...args);
        },
    };
});
vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({
    runDesktopPageOpsWasm: (...args: unknown[]) => mocks.runDesktopPageOpsWasm(...args),
}));
vi.mock('@electron/features/page-ops/main/resolveNativePageOpsPath', () => ({ resolveNativePageOpsPath: () => mocks.nativePageOpsPath }));

const { JobBroker } = await import('@electron/resources/jobBroker');
const { cropPages, removeCropFromPages } = await import('@electron/features/page-ops/main/crop');

const originalEnv = { ...process.env };

async function createPdf(path: string, options?: { inheritedCropBox?: [number, number, number, number] }) {
    const pdfDoc = await PDFDocument.create();
    const page = pdfDoc.addPage([200, 100]);

    if (options?.inheritedCropBox) {
        page.node.Parent()?.set(PDFName.of('CropBox'), pdfDoc.context.obj(options.inheritedCropBox));
    }

    await writeFile(path, await pdfDoc.save());
}

describe('page crop operations', () => {
    let tempDir = '';
    let pdfPath = '';

    beforeEach(async () => {
        vi.clearAllMocks();
        mocks.broker = new JobBroker({
            cpuTokens: 4,
            estimatedResidentBytes: 4 * 1024 ** 3,
            nativeProcesses: 1,
            ioWeight: 8,
        });
        mocks.readFileCount = 0;
        mocks.nativePageOpsPath = null;
        process.env = { ...originalEnv };
        tempDir = await mkdtemp(join(tmpdir(), 'page-crop-test-'));
        pdfPath = join(tempDir, 'sample.pdf');
    });

    afterEach(async () => {
        process.env = { ...originalEnv };
        if (tempDir) {
            await rm(tempDir, {
                recursive: true,
                force: true,
            });
        }
    });

    it('appends the native crop in place without parsing the document in JavaScript', async () => {
        await createPdf(pdfPath);
        mocks.nativePageOpsPath = '/native/evb-pdf-page-ops';
        let capturedRequest: TDesktopPageOpsRequest<'saveMutations'> | undefined;
        mocks.runDesktopPageOpsWasm.mockImplementation(async (_binaryPath: string, args: TDesktopPageOpsRequest) => {
            if (args.kind !== 'saveMutations') {
                throw new Error(`unexpected request ${args.kind}`);
            }
            capturedRequest = args;
            await writeFile(args.outputPath, '%PDF-1.7\nnative crop');
            return { report: {} };
        });
        const loadSpy = vi.spyOn(PDFDocument, 'load');
        let javaScriptParseCount = 0;

        try {
            await cropPages(pdfPath, [1], {
                top: 10,
                bottom: 10,
                left: 10,
                right: 10,
            });
        } finally {
            javaScriptParseCount = loadSpy.mock.calls.length;
            loadSpy.mockRestore();
        }

        expect(javaScriptParseCount).toBe(0);
        expect(capturedRequest).toMatchObject({ kind: 'saveMutations', inputPath: pdfPath, outputPath: pdfPath, mode: 'in-place' });
        expect(capturedRequest?.mutations).toEqual({
            pageCrops: [
                {
                    pageIndex: 0,
                    top: 10,
                    bottom: 10,
                    left: 10,
                    right: 10,
                },
            ],
        });
        await expect(readFile(pdfPath, 'utf8')).resolves.toBe('%PDF-1.7\nnative crop');
    });

    it.each([
        [
            'crop',
            () =>
                cropPages(
                    pdfPath,
                    [1],
                    {
                        top: 1,
                        bottom: 1,
                        left: 1,
                        right: 1,
                    },
                    9,
                ),
        ],
        ['removeCrop', () => removeCropFromPages(pdfPath, [1], 9)],
    ])('retains its broker lease when %s ends without termination proof', async (_kind, runOp) => {
        await createPdf(pdfPath);
        mocks.nativePageOpsPath = '/native/evb-pdf-page-ops';
        const unproven = markUnprovenNativeTermination(new Error('crop child hung'), 'crop child still alive');
        mocks.runDesktopPageOpsWasm.mockImplementationOnce(
            async (
                _binaryPath: string,
                _args: TDesktopPageOpsRequest,
                options: { brokerRun?: { onTerminationProof?: (proof: Promise<boolean>) => void } },
            ) => {
                options.brokerRun?.onTerminationProof?.(Promise.resolve(false));
                throw unproven;
            },
        );

        await expect(runOp()).rejects.toMatchObject({
            name: 'PdfPageOpsCapabilityError',
            code: 'native-failure',
            cause: unproven,
        });
        expect(mocks.broker!.getSnapshot()).toMatchObject({
            active: 1,
            used: { nativeProcesses: 1 },
        });
    });
});
