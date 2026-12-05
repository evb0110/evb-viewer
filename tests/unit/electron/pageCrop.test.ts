import type * as TViMockJobBroker from '@electron/resources/jobBroker';
import {mkdtemp, readFile, rm, writeFile} from 'fs/promises';
import {tmpdir} from 'os';
import {join} from 'path';
import {PDFDocument} from 'pdf-lib';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';

const mocks = vi.hoisted(() => ({
    broker: null as InstanceType<typeof TViMockJobBroker.JobBroker> | null,
    nativePageOpsPath: null as string | null,
    runNativeToolCommand: vi.fn(),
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
vi.mock('@electron/native-tools/runNativeToolCommand', () => ({
    runNativeToolCommand: (...args: unknown[]) => mocks.runNativeToolCommand(...args),
}));
vi.mock('@electron/features/page-ops/main/resolveNativePageOpsPath', () => ({resolveNativePageOpsPath: () => mocks.nativePageOpsPath}));

const {JobBroker} = await import('@electron/resources/jobBroker');
const {cropPages, removeCropFromPages} = await import('@electron/features/page-ops/main/crop');

const originalEnv = {...process.env};

async function createPdf(path: string) {
    const pdfDoc = await PDFDocument.create();
    pdfDoc.addPage([200, 100]);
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
        mocks.nativePageOpsPath = null;
        process.env = {...originalEnv};
        tempDir = await mkdtemp(join(tmpdir(), 'page-crop-test-'));
        pdfPath = join(tempDir, 'sample.pdf');
    });

    afterEach(async () => {
        process.env = {...originalEnv};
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
        let capturedArgs: string[] = [];
        let capturedMutations: unknown = null;
        mocks.runNativeToolCommand.mockImplementation(async (_binaryPath: string, args: string[]) => {
            capturedArgs = [...args];
            const mutationsPath = args[args.indexOf('--mutations-file') + 1]!;
            capturedMutations = JSON.parse(await readFile(mutationsPath, 'utf8'));
            await writeFile(args[args.indexOf('--output') + 1]!, '%PDF-1.7\nnative crop');
            return {
                exitCode: 0,
                stdout: '',
                stderr: '',
            };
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
        expect(capturedArgs[0]).toBe('save-mutations');
        expect(capturedArgs[capturedArgs.indexOf('--input') + 1]).toBe(pdfPath);
        expect(capturedArgs[capturedArgs.indexOf('--output') + 1]).toBe(pdfPath);
        expect(capturedArgs).toContain('--append');
        expect(capturedArgs).toContain('--append-in-place');
        expect(capturedMutations).toEqual({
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
        mocks.runNativeToolCommand.mockImplementationOnce(
            async (
                _binaryPath: string,
                _args: string[],
                options: {brokerRun?: {onTerminationProof?: (proof: Promise<boolean>) => void}},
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
            used: {nativeProcesses: 1},
        });
    });
});
