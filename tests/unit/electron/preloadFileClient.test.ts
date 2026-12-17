import type { IpcRenderer } from 'electron';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { DOCUMENTS_CHANNELS } from '@electron/features/documents/contract';
import { DOCX_EXPORT_STREAM_CHANNELS, DOCX_EXPORT_STREAM_MAX_CHUNK_BYTES } from '@contracts/docxExport';
import { createDocumentsPreloadStreams } from '@electron/features/documents/createDocumentsPreloadStreams';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';

class FakeMessagePort {
    readonly close = vi.fn();
    readonly start = vi.fn();
    readonly listeners = new Set<(event: MessageEvent) => void>();
    readonly postedMessages: unknown[] = [];
    readonly postedTransfers: Transferable[][] = [];
    shouldThrowOnChunk = false;
    onPostMessage?: (message: { type?: unknown }) => void;

    addEventListener(_type: 'message', listener: (event: MessageEvent) => void) {
        this.listeners.add(listener);
    }

    removeEventListener(_type: 'message', listener: (event: MessageEvent) => void) {
        this.listeners.delete(listener);
    }

    postMessage(message: { type?: unknown }, transfer?: Transferable[]) {
        if (this.shouldThrowOnChunk && message.type === 'chunk') {
            throw new Error('chunk post failed');
        }
        this.postedMessages.push(message);
        this.postedTransfers.push(transfer ?? []);
        this.onPostMessage?.(message);
    }

    emit(data: unknown) {
        for (const listener of this.listeners) {
            listener({ data } as MessageEvent);
        }
    }
}

describe('createDocumentsPreloadStreams', () => {
    const revisionOptions = {
        expectedDocumentRevisionToken: requireDocumentRevisionToken('revision-before-save'),
        workingCopyOnly: true as const,
    };

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('cancels a DOCX stream when a chunk exceeds its IPC bound', async () => {
        const ipcRenderer = {
            invoke: vi.fn(async (channel: string) => {
                if (channel === DOCX_EXPORT_STREAM_CHANNELS.begin) {
                    return { sessionId: 'docx-session' };
                }
                return true;
            }),
            send: vi.fn(),
            postMessage: vi.fn(),
        } satisfies Pick<IpcRenderer, 'invoke' | 'postMessage' | 'send'>;
        const client = createDocumentsPreloadStreams(ipcRenderer);

        const session = await client.beginDocxFileStream(requireDocumentRef('/tmp/export.docx'));
        await expect(
            Promise.resolve().then(() =>
                client.writeDocxFileStreamChunk(session.sessionId, new Uint8Array(DOCX_EXPORT_STREAM_MAX_CHUNK_BYTES + 1)),
            ),
        ).rejects.toThrow('writeDocxFileStreamChunk chunk exceeds maximum size');
        await expect(client.cancelDocxFileStream(session.sessionId)).resolves.toBe(true);
    });

    it('cancels exactly once when the renderer aborts during a DOCX chunk write', async () => {
        let resolveWriteStarted: (() => void) | undefined;
        const writeStarted = new Promise<void>((resolve) => {
            resolveWriteStarted = resolve;
        });
        let resolveCancelStarted: (() => void) | undefined;
        const cancelStarted = new Promise<void>((resolve) => {
            resolveCancelStarted = resolve;
        });
        let resolveWrite: (() => void) | undefined;
        const writeRelease = new Promise<void>((resolve) => {
            resolveWrite = resolve;
        });
        const ipcRenderer = {
            invoke: vi.fn(async (channel: string) => {
                if (channel === DOCX_EXPORT_STREAM_CHANNELS.begin) {
                    return { sessionId: 'docx-session' };
                }
                if (channel === DOCX_EXPORT_STREAM_CHANNELS.writeChunk) {
                    resolveWriteStarted?.();
                    await writeRelease;
                    return true;
                }
                if (channel === DOCX_EXPORT_STREAM_CHANNELS.cancel) {
                    resolveCancelStarted?.();
                    return true;
                }
                if (channel === DOCX_EXPORT_STREAM_CHANNELS.commit) {
                    throw new Error('DOCX commit must not be reached after renderer cancellation');
                }
                return true;
            }),
            send: vi.fn(),
            postMessage: vi.fn(),
        } satisfies Pick<IpcRenderer, 'invoke' | 'postMessage' | 'send'>;
        const client = createDocumentsPreloadStreams(ipcRenderer);
        const session = await client.beginDocxFileStream(requireDocumentRef('/tmp/export.docx'));
        const writePromise = client.writeDocxFileStreamChunk(session.sessionId, Uint8Array.of(1, 2));

        await writeStarted;
        await client.cancelDocxFileStream(session.sessionId);
        await cancelStarted;
        resolveWrite?.();

        await expect(writePromise).resolves.toBe(true);
        expect(ipcRenderer.invoke.mock.calls.filter(([channel]) => channel === DOCX_EXPORT_STREAM_CHANNELS.cancel)).toHaveLength(1);
        expect(ipcRenderer.invoke).not.toHaveBeenCalledWith(DOCX_EXPORT_STREAM_CHANNELS.commit, session.sessionId);
    });

    it('streams PDF persistence chunks with tight backing buffers without transferring ArrayBuffers', async () => {
        const port1 = new FakeMessagePort();
        const port2 = new FakeMessagePort();
        vi.stubGlobal(
            'MessageChannel',
            class {
                readonly port1 = port1;
                readonly port2 = port2;
            },
        );
        const ipcRenderer = {
            invoke: vi.fn(async (channel: string) => {
                if (channel === DOCUMENTS_CHANNELS.fileSavePdfDataBegin) {
                    return { sessionId: 'session-1' };
                }
                throw new Error(`Unexpected invoke: ${channel}`);
            }),
            send: vi.fn(),
            postMessage: vi.fn((channel: string) => {
                expect(channel).toBe(DOCUMENTS_CHANNELS.fileSavePdfDataPort);
                queueMicrotask(() => {
                    port1.emit({ type: 'ready' });
                });
            }),
        } satisfies Pick<IpcRenderer, 'invoke' | 'postMessage' | 'send'>;
        const chunkBytes = 8 * 1024 * 1024;
        const sourceBytes = new Uint8Array(chunkBytes + 3);
        sourceBytes[0] = 1;
        sourceBytes[chunkBytes] = 2;
        sourceBytes[sourceBytes.byteLength - 1] = 3;
        port1.onPostMessage = (message) => {
            if (isChunkMessage(message)) {
                queueMicrotask(() => {
                    port1.emit({
                        type: 'ack',
                        seq: message.seq,
                    });
                });
                return;
            }
            if (message.type === 'complete') {
                queueMicrotask(() => {
                    port1.emit({
                        type: 'result',
                        path: '/tmp/saved.pdf',
                        validation: {
                            isValid: true,
                            tool: 'native',
                            errors: [],
                            warnings: [],
                        },
                    });
                });
            }
        };
        const client = createDocumentsPreloadStreams(ipcRenderer);

        await expect(client.savePdfData(requireDocumentRef('/tmp/working.pdf'), sourceBytes, revisionOptions)).resolves.toMatchObject({
            isValid: true,
        });

        const chunks = port1.postedMessages.filter(isChunkMessage);
        expect(chunks).toHaveLength(2);
        expect(chunks[0]?.bytes.buffer).not.toBe(sourceBytes.buffer);
        expect(chunks[0]?.bytes.byteOffset).toBe(0);
        expect(chunks[0]?.bytes.byteLength).toBe(chunkBytes);
        expect(chunks[0]?.bytes[0]).toBe(1);
        expect(port1.postedTransfers[0]).toEqual([]);
        expect(port1.postedTransfers[0]).not.toContain(sourceBytes.buffer);
        expect(chunks[1]?.bytes.buffer).not.toBe(sourceBytes.buffer);
        expect(chunks[1]?.bytes.byteOffset).toBe(0);
        expect(chunks[1]?.bytes.byteLength).toBe(3);
        expect(chunks[1]?.bytes[0]).toBe(2);
        expect(chunks[1]?.bytes[2]).toBe(3);
        expect(port1.postedTransfers[1]).toEqual([]);
        expect(port1.postedTransfers[1]).not.toContain(sourceBytes.buffer);
    });

    it('rejects original-mode PDF persistence before opening an IPC session', async () => {
        const ipcRenderer = {
            invoke: vi.fn(),
            send: vi.fn(),
            postMessage: vi.fn(),
        } satisfies Pick<IpcRenderer, 'invoke' | 'postMessage' | 'send'>;
        const client = createDocumentsPreloadStreams(ipcRenderer);

        await expect(
            client.savePdfData(requireDocumentRef('/tmp/working.pdf'), Uint8Array.of(1), {
                expectedDocumentRevisionToken: requireDocumentRevisionToken('revision-before-save'),
            }),
        ).rejects.toThrow('workingCopyOnly must be true');
        expect(ipcRenderer.invoke).not.toHaveBeenCalled();
    });
});
function isChunkMessage(message: unknown): message is {
    type: 'chunk';
    seq: number;
    bytes: Uint8Array;
} {
    return Boolean(
        message &&
        typeof message === 'object' &&
        'type' in message &&
        message.type === 'chunk' &&
        'seq' in message &&
        typeof message.seq === 'number' &&
        'bytes' in message &&
        message.bytes instanceof Uint8Array,
    );
}
