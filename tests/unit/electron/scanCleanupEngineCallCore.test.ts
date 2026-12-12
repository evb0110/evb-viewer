import { existsSync } from 'node:fs';
import { mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { MessageChannel, type MessagePort } from 'node:worker_threads';
import { afterEach, describe, expect, it } from 'vitest';
import type { INativeWasmStandardExports } from '@contracts/admitNativeWasmTool';
import {
    SCAN_CLEANUP_WASM_ATTACHMENT_INPUT,
    SCAN_CLEANUP_WASM_OP_RENDER_PAGE,
    SCAN_CLEANUP_WASM_PLANES_RAW,
    SCAN_CLEANUP_WASM_REQUEST_MAGIC,
    SCAN_CLEANUP_WASM_REQUEST_VERSION,
    SCAN_CLEANUP_WASM_SUB_PAGE_STAGE_RENDER,
} from '@contracts/scan-cleanup/browserScanCleanupWasm.generated';
import {
    createScanCleanupEngineCallServer,
    type IScanCleanupEngineCallServer,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineCallCore';
import {
    SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS,
    type IScanCleanupEngineRequest,
    type TScanCleanupEngineWorkerReply,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineProtocol';

type TVariant = 'single' | 'threads';

interface IDecodedFrame {
    magic: string;
    header: number[];
    json: string;
    attachments: Array<{ role: number; bytes: number[] }>;
}

interface IEngineDouble {
    exports: INativeWasmStandardExports;
    frames: IDecodedFrame[];
    liveAllocations: Map<number, number>;
    setFault: () => void;
    /** Answers with one composite gray8 plane holding the first attachment's bytes. */
    echo: (frame: IDecodedFrame, detailsJson?: string) => number;
    fail: (status: number, envelope: string) => number;
}

type TRunBehavior = (frame: IDecodedFrame, engine: IEngineDouble) => number;

const FAULT_CELL = 16;
const OUTPUT_AT = 64 * 1024;
const ERROR_AT = 96 * 1024;
const WIDTH = 4;
const HEIGHT = 2;
const PIXELS = [0, 32, 64, 96, 128, 160, 192, 255];
const ports: MessagePort[] = [];
const tempDirs: string[] = [];

afterEach(async () => {
    for (const port of ports.splice(0)) {
        port.close();
    }
    await Promise.all(tempDirs.splice(0).map((dir) => rm(dir, { recursive: true, force: true })));
});

// Frames are little-endian, as are all Desktop targets.
const u32 = (...values: number[]) => Buffer.from(Uint32Array.from(values).buffer);

function encodeResultFrame(data: Uint8Array, detailsJson = '{"details":true}'): Uint8Array {
    const page = Buffer.from('{"page":1}');
    const details = Buffer.from(detailsJson);
    const metadata = Buffer.from('{"output":0}');
    // One output holding a composite gray8 raw plane: role 1, kind 1, encoding 0.
    return Buffer.concat([
        u32(page.byteLength, details.byteLength, 1),
        page,
        details,
        u32(metadata.byteLength, 1),
        metadata,
        u32(1, 1, 0, WIDTH, HEIGHT, data.byteLength),
        data,
    ]);
}

/** A linear-memory engine double that decodes the real request frame and answers with a real result frame. */
function createEngineDouble(
    variant: TVariant,
    server: IScanCleanupEngineCallServer,
    behavior: TRunBehavior,
    memoryPages = 2,
): IEngineDouble {
    const memory = new WebAssembly.Memory({ initial: memoryPages, maximum: memoryPages, shared: variant === 'threads' });
    const liveAllocations = new Map<number, number>();
    const frames: IDecodedFrame[] = [];
    let nextPointer = 1024;
    let outputLength = 0;
    let errorLength = 0;
    const writeAt = (at: number, bytes: Uint8Array) => {
        new Uint8Array(memory.buffer).set(bytes, at);
        return bytes.byteLength;
    };
    const engine: IEngineDouble = {
        frames,
        liveAllocations,
        setFault: () => Atomics.store(new Int32Array(memory.buffer), FAULT_CELL >>> 2, 1),
        echo: (frame, detailsJson?: string) => {
            outputLength = writeAt(OUTPUT_AT, encodeResultFrame(Uint8Array.from(frame.attachments[0]!.bytes), detailsJson));
            return 0;
        },
        fail: (status, envelope) => {
            errorLength = writeAt(ERROR_AT, new TextEncoder().encode(envelope));
            return status;
        },
        exports: {
            memory,
            alloc: (length) => {
                const pointer = nextPointer;
                nextPointer += Math.ceil(length / 8) * 8;
                liveAllocations.set(pointer, length);
                return pointer;
            },
            free: (pointer) => {
                liveAllocations.delete(pointer);
            },
            run: (pointer, length) => {
                const bytes = new Uint8Array(memory.buffer, pointer, length).slice();
                const view = new DataView(bytes.buffer);
                const header = Array.from({ length: 5 }, (_, index) => view.getUint32(4 + index * 4, true));
                const attachmentCount = header[4]!;
                let offset = 24 + attachmentCount * 8;
                const json = new TextDecoder().decode(bytes.subarray(offset, offset + header[3]!));
                offset += header[3]!;
                const attachments = Array.from({ length: attachmentCount }, (_, index) => {
                    const size = view.getUint32(28 + index * 8, true);
                    const attachment = {
                        role: view.getUint32(24 + index * 8, true),
                        bytes: Array.from(bytes.subarray(offset, offset + size)),
                    };
                    offset += size;
                    return attachment;
                });
                const frame = { magic: new TextDecoder().decode(bytes.subarray(0, 4)), header, json, attachments };
                frames.push(frame);
                server.reportProgress(SCAN_CLEANUP_WASM_SUB_PAGE_STAGE_RENDER, 1, 2);
                return behavior(frame, engine);
            },
            outputPtr: () => OUTPUT_AT,
            outputLen: () => outputLength,
            errorPtr: () => ERROR_AT,
            errorLen: () => errorLength,
        },
    };
    return engine;
}

async function setup(variant: TVariant, behavior: TRunBehavior, memoryPages = 2) {
    const channel = new MessageChannel();
    ports.push(channel.port1, channel.port2);
    const replies: TScanCleanupEngineWorkerReply[] = [];
    channel.port2.on('message', (message: TScanCleanupEngineWorkerReply) => replies.push(message));
    const server = createScanCleanupEngineCallServer(channel.port1);
    const engine = createEngineDouble(variant, server, behavior, memoryPages);
    server.attach({
        variant,
        exports: engine.exports,
        moduleSha256: 'a'.repeat(64),
        ...(variant === 'threads'
            ? { isFaulted: () => Atomics.load(new Int32Array(engine.exports.memory.buffer), FAULT_CELL >>> 2) !== 0 }
            : {}),
    });
    const dir = await mkdtemp(join(tmpdir(), 'evb-scan-cleanup-call-core-'));
    tempDirs.push(dir);
    const inputPath = join(dir, 'input.raw');
    await writeFile(inputPath, Uint8Array.from(PIXELS));
    const outputPath = join(dir, 'out.pnm');
    const request: IScanCleanupEngineRequest = {
        operation: 'render-page',
        requestJson: '{"options":"κ"}',
        attachments: [{ role: 'input', path: inputPath }],
        outputs: [{ outputIndex: 0, role: 'composite', path: outputPath, encoding: 'pnm' }],
    };
    const call = async (
        callId: number,
        override: Partial<IScanCleanupEngineRequest> = {},
        extra: { requestJsonPath?: string; reportStagePath?: string } = {},
    ) => {
        channel.port2.postMessage({ type: 'call', callId, request: { ...request, ...override }, ...extra });
        await expect.poll(() => replies.some((reply) => reply.type === 'call-result' && reply.callId === callId)).toBe(true);
        return replies.find((reply) => reply.type === 'call-result' && reply.callId === callId)!;
    };
    return { server, engine, replies, dir, inputPath, outputPath, call };
}

describe('scan-cleanup engine call core', () => {
    it.each(['single', 'threads'] as const)(
        '%s: frames the request, stages a PNM partial, and frees the request buffer',
        async (variant) => {
            const { server, engine, replies, dir, outputPath, call } = await setup(variant, (frame, engine) => engine.echo(frame));
            server.reportProgress(SCAN_CLEANUP_WASM_SUB_PAGE_STAGE_RENDER, 0, 2);

            const reply = await call(7);

            expect(engine.frames).toEqual([
                {
                    magic: SCAN_CLEANUP_WASM_REQUEST_MAGIC,
                    header: [SCAN_CLEANUP_WASM_REQUEST_VERSION, SCAN_CLEANUP_WASM_OP_RENDER_PAGE, SCAN_CLEANUP_WASM_PLANES_RAW, 16, 1],
                    json: '{"options":"κ"}',
                    attachments: [{ role: SCAN_CLEANUP_WASM_ATTACHMENT_INPUT, bytes: PIXELS }],
                },
            ]);
            // Progress reaches the parent only while the call is inside `run`.
            expect(replies.filter((message) => message.type === 'progress')).toEqual([
                { type: 'progress', callId: 7, stage: 'render', completed: 1, total: 2 },
            ]);
            expect(reply).toMatchObject({
                ok: true,
                result: {
                    variant,
                    moduleSha256: 'a'.repeat(64),
                    pageMetadataJson: '{"page":1}',
                    detailsJson: '{"details":true}',
                    outputs: [
                        {
                            outputIndex: 0,
                            metadataJson: '{"output":0}',
                            planes: [
                                {
                                    role: 'composite',
                                    kind: 'gray8',
                                    encoding: 'pnm',
                                    width: WIDTH,
                                    height: HEIGHT,
                                    path: outputPath,
                                    bytesWritten: 19,
                                },
                            ],
                        },
                    ],
                    linearMemoryBytes: 128 * 1024,
                },
            });
            // Only the private partial is staged; the main thread commits after exit proof.
            expect(existsSync(outputPath)).toBe(false);
            expect([...(await readFile(`${outputPath}.partial-7`))]).toEqual([
                ...Buffer.from(`P5\n${WIDTH} ${HEIGHT}\n255\n`, 'ascii'),
                ...PIXELS,
            ]);
            expect(engine.liveAllocations.size).toBe(0);
            expect((await readdir(dir)).sort()).toEqual(['input.raw', 'out.pnm.partial-7']);

            // Spilled requestJsonPath and oversized reportStagePath round-trip without crossing inline JSON limits.
            if (variant === 'single') {
                const largeDetails = JSON.stringify({ bulk: 'z'.repeat(SCAN_CLEANUP_ENGINE_IPC_INLINE_JSON_MAX_CHARS + 64) });
                const spillSetup = await setup('single', (frame, self) => self.echo(frame, largeDetails), 6);
                const requestJsonPath = join(spillSetup.dir, 'spilled-request.json');
                const reportStagePath = join(spillSetup.dir, 'spilled-report.json');
                await writeFile(requestJsonPath, '{"from":"file"}', 'utf8');
                const spillReply = await spillSetup.call(8, { requestJson: '' }, { requestJsonPath, reportStagePath });
                expect(spillSetup.engine.frames[0]?.json).toBe('{"from":"file"}');
                expect(spillReply).toMatchObject({
                    type: 'call-result',
                    callId: 8,
                    ok: true,
                    result: {
                        pageMetadataJson: '',
                        detailsJson: '',
                        reportFile: {
                            path: reportStagePath,
                            bytesWritten: expect.any(Number),
                        },
                    },
                });
                const spilled = JSON.parse(await readFile(reportStagePath, 'utf8')) as {
                    pageMetadataJson: string;
                    detailsJson: string;
                    outputMetadataJsons: string[];
                };
                expect(spilled).toEqual({
                    pageMetadataJson: '{"page":1}',
                    detailsJson: largeDetails,
                    outputMetadataJsons: ['{"output":0}'],
                });
            }
        },
    );

    it.each([
        ['single', 'Scan-cleanup WASM engine returned an error'],
        ['threads', 'Scan-cleanup threaded WASM engine returned an error'],
    ] as const)('%s: reports engine status errors without faulting and still frees the request', async (variant, fallback) => {
        const { engine, dir, call } = await setup(variant, (_frame, engine) => engine.fail(1, ''));
        expect(await call(1)).toEqual({ type: 'call-result', callId: 1, ok: false, code: 'ENGINE_FAILED', error: fallback });

        const coded = await setup(variant, (_frame, engine) =>
            engine.fail(1, JSON.stringify({ message: 'bad xref', code: 'corrupt-xref' })),
        );
        expect(await coded.call(2)).toEqual({
            type: 'call-result',
            callId: 2,
            ok: false,
            code: 'ENGINE_FAILED',
            error: 'bad xref',
            nativeErrorCode: 'corrupt-xref',
        });
        expect(engine.liveAllocations.size + coded.engine.liveAllocations.size).toBe(0);
        expect(await readdir(dir)).toEqual(['input.raw']);
    });

    it.each(['single', 'threads'] as const)('%s: rejects an output that aliases an input before running the engine', async (variant) => {
        const { engine, inputPath, call } = await setup(variant, (frame, engine) => engine.echo(frame));
        const reply = await call(3, { outputs: [{ outputIndex: 0, role: 'composite', path: inputPath, encoding: 'pnm' }] });
        expect(reply).toMatchObject({ ok: false, code: 'ENGINE_INVALID_REQUEST' });
        expect(engine.frames).toHaveLength(0);
        expect([...(await readFile(inputPath))]).toEqual(PIXELS);
    });

    it('threads: a Rayon fault leaves the allocator untouched, stages nothing, and poisons later calls', async () => {
        const { engine, dir, call } = await setup('threads', (_frame, self) => {
            self.setFault();
            return -2;
        });

        expect(await call(4)).toEqual({
            type: 'call-result',
            callId: 4,
            ok: false,
            code: 'ENGINE_FAILED',
            error: 'Scan-cleanup threaded WASM engine faulted while executing request',
            faulted: true,
        });
        // A dead thread may hold the allocator lock, so the request buffer is never freed.
        expect(engine.liveAllocations.size).toBe(1);
        expect(await readdir(dir)).toEqual(['input.raw']);

        expect(await call(5)).toMatchObject({
            ok: false,
            error: 'Scan-cleanup threaded WASM engine faulted before request execution',
            faulted: true,
        });
        expect(engine.frames).toHaveLength(1);
        expect(engine.liveAllocations.size).toBe(1);
    });

    it('single: a trapped run is a plain engine failure that still frees the request', async () => {
        const { engine, call } = await setup('single', () => {
            throw new WebAssembly.RuntimeError('unreachable');
        });
        expect(await call(6)).toEqual({ type: 'call-result', callId: 6, ok: false, code: 'ENGINE_FAILED', error: 'unreachable' });
        expect(engine.liveAllocations.size).toBe(0);
    });
});
