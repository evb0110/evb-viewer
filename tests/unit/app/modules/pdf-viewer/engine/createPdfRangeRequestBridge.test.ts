import {requireDocumentRef} from '@contracts/documentRef';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {PDFDataRangeTransport} from 'pdfjs-dist/legacy/build/pdf.mjs';
import {
    createPdfRangeRequestBridge,
    type IPdfPreloadedRange,
} from '@app/modules/pdf-viewer/engine/pdf-document-source/createPdfRangeRequestBridge';

const documentMocks = vi.hoisted(() => ({readFileRange: vi.fn()}));

vi.mock('@app/utils/platform', async () => {
    const {createElectronPlatformApiFixture} = await import('@tests/helpers/createElectronPlatformApiFixture');
    const platformApi = createElectronPlatformApiFixture({documentFiles: documentMocks});
    return {getPlatformAPI: () => platformApi};
});
vi.mock('@app/utils/pdfRenderTrace', () => ({logPdfRenderTrace: vi.fn()}));

const DELIVERY_BYTES = 1024 * 1024;

interface IRangeDelivery {
    begin: number;
    bytes: Uint8Array;
    isLast?: boolean;
}

class TestTransport extends PDFDataRangeTransport {
    constructor(private readonly deliveries: IRangeDelivery[]) {
        super(2 * 1024 * 1024 * 1024, null);
    }

    override onDataRange(begin: number, bytes: Uint8Array | null, isLast?: boolean) {
        if (!bytes) {
            throw new Error('Test transport received an empty range chunk');
        }
        const delivery: IRangeDelivery = {
            begin,
            bytes,
        };
        if (isLast !== undefined) {
            delivery.isLast = isLast;
        }
        this.deliveries.push(delivery);
    }
}

function createTransport(deliveries: IRangeDelivery[]) {
    return new TestTransport(deliveries);
}

function attachTransport(
    transport: TestTransport,
    getRenderVersion: () => number = () => 1,
    preloadedRanges: readonly IPdfPreloadedRange[] = [],
) {
    const bridge = createPdfRangeRequestBridge({
        getRenderVersion,
        onRangeReadFailure: vi.fn(),
    });
    const rangeFailure = bridge.createRangeReadFailureHandler();
    bridge.attachRangeRequestHandler(
        transport,
        {
            kind: 'path',
            path: requireDocumentRef('/tmp/sparse-2gib.pdf'),
            size: 2 * 1024 * 1024 * 1024,
        },
        1,
        rangeFailure,
        preloadedRanges,
    );
    return {
        bridge,
        rangeFailure,
    };
}

function createPatternChunk(offset: number, length: number, useArrayBuffer = false) {
    const bytes = useArrayBuffer ? new Uint8Array(new ArrayBuffer(length)) : new Uint8Array(length);
    for (let index = 0; index < length; index += 1) {
        bytes[index] = (offset + index) % 251;
    }
    return bytes;
}

describe('createPdfRangeRequestBridge', () => {
    beforeEach(() => {
        documentMocks.readFileRange.mockReset();
    });

    afterEach(() => {
        vi.restoreAllMocks();
    });

    it('drops a read that becomes stale without delivering bytes to the retired transport', async () => {
        const deliveries: IRangeDelivery[] = [];
        const transport = createTransport(deliveries);
        let renderVersion = 1;
        const pendingRead = Promise.withResolvers<Uint8Array>();
        documentMocks.readFileRange.mockReturnValueOnce(pendingRead.promise);
        const {rangeFailure} = attachTransport(transport, () => renderVersion);

        transport.requestDataRange!(512, 1024 * 1024 + 512);
        await vi.waitFor(() => expect(documentMocks.readFileRange).toHaveBeenCalledOnce());
        renderVersion = 2;
        pendingRead.resolve(createPatternChunk(512, DELIVERY_BYTES));
        await vi.waitFor(() => expect(documentMocks.readFileRange).toHaveBeenCalledOnce());
        rangeFailure.complete();

        expect(deliveries).toHaveLength(0);
    });

    it('serializes overlapping requests and preserves each request output order', async () => {
        const deliveries: IRangeDelivery[] = [];
        const transport = createTransport(deliveries);
        const reads: Array<PromiseWithResolvers<Uint8Array>> = [];
        documentMocks.readFileRange.mockImplementation(() => {
            const pendingRead = Promise.withResolvers<Uint8Array>();
            reads.push(pendingRead);
            return pendingRead.promise;
        });
        const {rangeFailure} = attachTransport(transport);

        transport.requestDataRange!(0, DELIVERY_BYTES);
        transport.requestDataRange!(DELIVERY_BYTES, 2 * DELIVERY_BYTES);
        await vi.waitFor(() => expect(reads).toHaveLength(1));
        reads[0]!.resolve(createPatternChunk(0, DELIVERY_BYTES));
        await vi.waitFor(() => expect(reads).toHaveLength(2));
        expect(deliveries).toHaveLength(1);
        expect(deliveries[0]?.bytes[0]).toBe(0);
        reads[1]!.resolve(createPatternChunk(DELIVERY_BYTES, DELIVERY_BYTES));
        await vi.waitFor(() => expect(deliveries).toHaveLength(2));
        rangeFailure.complete();

        expect(deliveries.map((delivery) => delivery.bytes[0])).toEqual([0, DELIVERY_BYTES % 251]);
        expect(deliveries.every((delivery) => delivery.bytes.byteLength === DELIVERY_BYTES)).toBe(true);
    });

    it('delivers an owned ArrayBuffer directly without copying for sub-1MiB and 1MiB reads even when transport detaches it', async () => {
        const receivedBuffers: ArrayBufferLike[] = [];
        const deliveredLengths: number[] = [];
        const deliveredFirstBytes: number[] = [];
        const transport = new (class extends PDFDataRangeTransport {
            constructor() {
                super(2 * 1024 * 1024 * 1024, null);
            }

            override onDataRange(_begin: number, bytes: Uint8Array | null) {
                if (!bytes) {
                    throw new Error('empty');
                }
                receivedBuffers.push(bytes.buffer);
                deliveredLengths.push(bytes.byteLength);
                deliveredFirstBytes.push(bytes[0]!);
                // Simulate PDF.js transferring the exact-sized ArrayBuffer to its worker (detaches bytes.buffer).
                structuredClone(bytes, {transfer: [bytes.buffer as ArrayBuffer]});
            }
        })();

        const subChunk = createPatternChunk(64, 65_536, true);
        const subChunkBuffer = subChunk.buffer;
        const fullChunk = createPatternChunk(128, DELIVERY_BYTES, true);
        const fullChunkBuffer = fullChunk.buffer;
        documentMocks.readFileRange.mockResolvedValueOnce(subChunk).mockResolvedValueOnce(fullChunk);
        const {rangeFailure} = attachTransport(transport as unknown as TestTransport);

        transport.requestDataRange!(64, 64 + 65_536);
        transport.requestDataRange!(128, 128 + DELIVERY_BYTES);
        await vi.waitFor(() => expect(deliveredLengths).toHaveLength(2));
        rangeFailure.complete();

        expect(receivedBuffers[0]).toBe(subChunkBuffer);
        expect(receivedBuffers[1]).toBe(fullChunkBuffer);
        expect(deliveredLengths).toEqual([65_536, DELIVERY_BYTES]);
        expect(deliveredFirstBytes).toEqual([64 % 251, 128 % 251]);
    });

    it('safely slices partial views into exact owned ArrayBuffers without retaining the parent buffer', async () => {
        const deliveries: IRangeDelivery[] = [];
        const transport = createTransport(deliveries);
        const parent = createPatternChunk(0, 128 * 1024, true);
        const partialView = parent.subarray(16, 16 + 4096);
        documentMocks.readFileRange.mockResolvedValueOnce(partialView);
        const {rangeFailure} = attachTransport(transport);

        transport.requestDataRange!(16, 16 + 4096);
        await vi.waitFor(() => expect(deliveries).toHaveLength(1));
        rangeFailure.complete();

        const delivered = deliveries[0]!.bytes;
        expect(delivered.buffer).not.toBe(parent.buffer);
        expect(delivered.byteOffset).toBe(0);
        expect(delivered.byteLength).toBe(4096);
        expect(delivered.buffer.byteLength).toBe(4096);
        expect(delivered[0]).toBe(16 % 251);
    });
});
