/// <reference lib="webworker" />
import '@app/platform/legacyBrowserBuiltins';
import { loadPdfTileWasm } from '@app/platform/browser-api/loadPdfTileWasm';
import { handlePrecompiledWasmModuleMessage, wasmMemoryHighWaterBytes } from '@app/platform/browser/loadWasmWithDeadline';
import { toTransferableUint8Array } from '@app/platform/browser/toTransferableUint8Array';
import { getErrorMessage } from '@app/utils/error';
import { assertNever } from '@contracts/assertNever';
import type { TNativeErrorCode } from '@contracts/nativeErrors';
import { PDF_PAGE_IMAGE_REQUEST_SCHEMA, type TPdfPageTileRequest } from '@contracts/pdfPageImage';
import { isWasmRuntimeError, openPdfPageTileSession, renderPdfPageTile, type IPdfPageTileSession } from 'evb-pdf-rs';
import * as v from 'valibot';

declare const self: DedicatedWorkerGlobalScope;

const MAX_RETAINED_TILE_BYTES = 64 * 1024 * 1024;

const RETAIN_SCHEMA = v.strictObject({
    key: v.string(),
    id: v.optional(v.pipe(v.number(), v.integer())),
});

const RELEASE_MESSAGE_SCHEMA = v.strictObject({
    type: v.literal('release'),
    id: v.optional(v.pipe(v.number(), v.integer())),
});

const RENDER_MESSAGE_SCHEMA = v.strictObject({
    type: v.literal('render'),
    requestId: v.pipe(v.number(), v.integer(), v.minValue(1)),
    request: PDF_PAGE_IMAGE_REQUEST_SCHEMA,
    slice: v.optional(v.instance(Blob)),
    retain: v.optional(RETAIN_SCHEMA),
});

const WORKER_MESSAGE_SCHEMA = v.variant('type', [RELEASE_MESSAGE_SCHEMA, RENDER_MESSAGE_SCHEMA]);

export type TBrowserPdfTileWorkerMessage = v.InferInput<typeof WORKER_MESSAGE_SCHEMA>;

export type TBrowserPdfTileWorkerReply =
    | { requestId: number; status: 'ok'; pixels: Uint8Array<ArrayBuffer>; retained: boolean }
    | { requestId: number; status: 'miss' }
    | { requestId: number; status: 'failed'; code: TNativeErrorCode; message: string };

interface IRetainedTileSession {
    readonly key: string;
    readonly id: number | undefined;
    readonly session: IPdfPageTileSession;
}

function hasLargeTilePreparation(session: IPdfPageTileSession, sliceBytes: number) {
    return (session.memory?.buffer.byteLength ?? 0) - sliceBytes > MAX_RETAINED_TILE_BYTES;
}

export function createBrowserPdfTileWorkerController(postMessage: (reply: TBrowserPdfTileWorkerReply, transfer?: Transferable[]) => void) {
    let activeSession: IRetainedTileSession | undefined;
    let releaseGeneration = 0;

    function releaseSession(id?: number) {
        releaseGeneration += 1;
        if (id === undefined || id === activeSession?.id) {
            activeSession?.session.close();
            activeSession = undefined;
        }
    }

    function postReply(reply: TBrowserPdfTileWorkerReply) {
        if (reply.status === 'ok') {
            postMessage(reply, [reply.pixels.buffer]);
            return;
        }
        postMessage(reply);
    }

    function postValidatedPixels(requestId: number, request: TPdfPageTileRequest, pixels: Uint8Array<ArrayBuffer>, retained: boolean) {
        const expectedBytes = request.width * request.height * 4;
        if (!(pixels instanceof Uint8Array) || pixels.byteLength !== expectedBytes) {
            postReply({
                requestId,
                status: 'failed',
                code: 'invalid-request',
                message: 'Page tile renderer returned malformed output',
            });
            return;
        }
        postReply({
            requestId,
            status: 'ok',
            pixels: toTransferableUint8Array(pixels),
            retained,
        });
    }

    function postPaintError(requestId: number, error: unknown) {
        postReply({
            requestId,
            status: 'failed',
            code: isWasmRuntimeError(error) ? 'too-large' : 'native-failure',
            message: `Page tile rendering failed: ${getErrorMessage(error)}`,
        });
    }

    async function handleRender(message: v.InferOutput<typeof RENDER_MESSAGE_SCHEMA>) {
        const { requestId, request, slice, retain } = message;
        if ('resource' in request) {
            postReply({
                requestId,
                status: 'failed',
                code: 'invalid-request',
                message: 'Invalid page tile request',
            });
            return;
        }

        if (slice === undefined) {
            if (!activeSession || !retain || activeSession.key !== retain.key) {
                postReply({ requestId, status: 'miss' });
                return;
            }
            const current = activeSession;
            let pixels: Uint8Array<ArrayBuffer>;
            try {
                pixels = current.session.render(request);
            } catch (error) {
                releaseSession();
                postPaintError(requestId, error);
                return;
            }
            let retained = true;
            if (current.id === undefined && (current.session.memory?.buffer.byteLength ?? Infinity) > 2 * wasmMemoryHighWaterBytes()) {
                releaseSession();
                retained = false;
            }
            postValidatedPixels(requestId, request, pixels, retained);
            return;
        }

        releaseSession();
        const generationAtStart = releaseGeneration;

        let sliceBytes: Uint8Array<ArrayBuffer>;
        try {
            sliceBytes = new Uint8Array(await slice.arrayBuffer());
        } catch (error) {
            postReply({
                requestId,
                status: 'failed',
                code: 'io',
                message: `Could not read viewer slice: ${getErrorMessage(error)}`,
            });
            return;
        }

        let tileModule: WebAssembly.Module;
        try {
            tileModule = await loadPdfTileWasm();
        } catch (error) {
            postReply({
                requestId,
                status: 'failed',
                code: error instanceof Error && error.name === 'TimeoutError' ? 'timeout' : 'io',
                message: `The browser PDF tile renderer could not be loaded: ${getErrorMessage(error)}`,
            });
            return;
        }

        const canRetain = retain !== undefined && releaseGeneration === generationAtStart;
        if (!canRetain) {
            try {
                const pixels = renderPdfPageTile(tileModule, sliceBytes, request);
                postValidatedPixels(requestId, request, pixels, false);
            } catch (error) {
                postPaintError(requestId, error);
            }
            return;
        }

        let session: IPdfPageTileSession | undefined;
        try {
            session = openPdfPageTileSession(tileModule, sliceBytes);
            const wasExpensive = retain.id !== undefined || hasLargeTilePreparation(session, sliceBytes.byteLength);
            const pixels = session.render(request);
            let retained = false;
            if (
                retain.id === undefined &&
                (!wasExpensive || (session.memory?.buffer.byteLength ?? Infinity) > 2 * wasmMemoryHighWaterBytes())
            ) {
                session.close();
                session = undefined;
            } else {
                activeSession = { key: retain.key, id: retain.id, session };
                session = undefined;
                retained = true;
            }
            postValidatedPixels(requestId, request, pixels, retained);
        } catch (error) {
            session?.close();
            releaseSession();
            postPaintError(requestId, error);
        }
    }

    return {
        async handleMessage(data: unknown) {
            if (handlePrecompiledWasmModuleMessage(data)) {
                return;
            }
            const parsed = v.safeParse(WORKER_MESSAGE_SCHEMA, data, { abortEarly: true });
            if (!parsed.success) {
                return;
            }
            switch (parsed.output.type) {
                case 'release':
                    releaseSession(parsed.output.id);
                    return;
                case 'render':
                    await handleRender(parsed.output);
                    return;
                default:
                    return assertNever(parsed.output);
            }
        },
        dispose() {
            releaseSession();
        },
    };
}

const isDedicatedWorkerGlobal =
    typeof self !== 'undefined' && typeof Reflect.get(self, 'window') === 'undefined' && typeof self.postMessage === 'function';

if (isDedicatedWorkerGlobal) {
    const controller = createBrowserPdfTileWorkerController((reply, transfer) => {
        if (transfer && transfer.length > 0) {
            self.postMessage(reply, transfer);
        } else {
            self.postMessage(reply);
        }
    });
    self.addEventListener('message', (event: MessageEvent<unknown>) => {
        void controller.handleMessage(event.data);
    });
}
