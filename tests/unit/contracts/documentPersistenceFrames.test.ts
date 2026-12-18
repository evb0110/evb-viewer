import { describe, expect, it } from 'vitest';
import {
    PDF_PERSISTENCE_DEFAULT_ACK_TIMEOUT_MS,
    PDF_PERSISTENCE_DEFAULT_CHUNK_BYTES,
    PDF_PERSISTENCE_DEFAULT_MAX_IN_FLIGHT_CHUNKS,
    PDF_PERSISTENCE_DEFAULT_PROGRESS_TIMEOUT_MS,
    PDF_PERSISTENCE_DEFAULT_RESULT_TIMEOUT_MS,
    SERIALIZED_PDF_PERSISTENCE_PROTOCOL_VERSION,
    createPdfPersistenceCancelFrame,
    createPdfPersistenceChunkFrame,
    createPdfPersistenceCompleteFrame,
    isPdfPersistencePreloadToMainPayload,
    isSerializedPdfPersistenceLimits,
    normalizePdfPersistencePreloadToMainPayload,
    parsePdfPersistenceMainToPreloadFrame,
} from '@contracts/documentPersistenceFrames';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireLeaseId } from '@contracts/shared';

const validValidation = {
    isValid: true,
    tool: 'native' as const,
    errors: [],
    warnings: [],
};
const validStagedOutput = {
    receiptVersion: 1 as const,
    artifactKind: 'pdf' as const,
    path: requireDocumentRef('/tmp/staged.pdf'),
    size: 512,
    sha256: 'a'.repeat(64),
    fileIdentity: {
        platform: 'posix' as const,
        deviceId: '1',
        inode: '2',
    },
    validations: {
        structureCheck: true,
        structureResult: validValidation,
        tailCheck: true,
        semanticCheck: false,
        fsynced: true,
    },
    leaseId: requireLeaseId('lease-1'),
    revision: null,
};

function wrapMessageEventPayload(payload: unknown, depth: number) {
    let currentPayload = payload;
    for (let index = 0; index < depth; index += 1) {
        currentPayload = {
            data: currentPayload,
            ports: [],
        };
    }
    return currentPayload;
}

describe('document persistence frame contracts', () => {
    it('validates negotiated serialized PDF persistence limits', () => {
        const limits = {
            protocolVersion: SERIALIZED_PDF_PERSISTENCE_PROTOCOL_VERSION,
            maxChunkBytes: PDF_PERSISTENCE_DEFAULT_CHUNK_BYTES,
            maxInFlightChunks: PDF_PERSISTENCE_DEFAULT_MAX_IN_FLIGHT_CHUNKS,
            maxTotalBytes: 1024,
            ackTimeoutMs: PDF_PERSISTENCE_DEFAULT_ACK_TIMEOUT_MS,
            progressTimeoutMs: PDF_PERSISTENCE_DEFAULT_PROGRESS_TIMEOUT_MS,
            resultTimeoutMs: PDF_PERSISTENCE_DEFAULT_RESULT_TIMEOUT_MS,
        };

        expect(isSerializedPdfPersistenceLimits(limits)).toBe(true);
        expect(
            isSerializedPdfPersistenceLimits({
                ...limits,
                protocolVersion: SERIALIZED_PDF_PERSISTENCE_PROTOCOL_VERSION + 1,
            }),
        ).toBe(false);
        expect(
            isSerializedPdfPersistenceLimits({
                ...limits,
                maxChunkBytes: 0,
            }),
        ).toBe(false);
        expect(
            isSerializedPdfPersistenceLimits({
                ...limits,
                progressTimeoutMs: undefined,
            }),
        ).toBe(false);
    });

    it('normalizes malformed error frames without accepting unknown codes or phases', () => {
        expect(
            parsePdfPersistenceMainToPreloadFrame({
                type: 'error',
                code: 'FUTURE_CODE',
                phase: 'future-phase',
                retryable: true,
                expected: true,
                error: 'future failed',
                seq: 4,
            }),
        ).toEqual({
            type: 'error',
            code: 'UNKNOWN',
            phase: 'streaming',
            retryable: true,
            expected: true,
            error: 'future failed',
            seq: 4,
        });

        expect(
            parsePdfPersistenceMainToPreloadFrame({
                type: 'ack',
                seq: 1.5,
            }),
        ).toBeNull();
        expect(
            parsePdfPersistenceMainToPreloadFrame({
                type: 'staged',
                sessionId: 'session-1',
                stagedOutput: null,
                validation: validValidation,
            }),
        ).toBeNull();
        // Main re-validates the staged artifact on commit, so preload passes it through.
        expect(
            parsePdfPersistenceMainToPreloadFrame({
                type: 'staged',
                sessionId: 'session-1',
                stagedOutput: validStagedOutput,
                validation: validValidation,
            }),
        ).toEqual({
            type: 'staged',
            sessionId: 'session-1',
            stagedOutput: validStagedOutput,
            validation: validValidation,
        });
    });

    it('validates preload-to-main payloads per frame type', () => {
        expect(isPdfPersistencePreloadToMainPayload(createPdfPersistenceCompleteFrame())).toBe(true);
        expect(isPdfPersistencePreloadToMainPayload(createPdfPersistenceCancelFrame())).toBe(true);
        expect(isPdfPersistencePreloadToMainPayload(createPdfPersistenceChunkFrame(0, new Uint8Array([1])))).toBe(true);
        expect(
            isPdfPersistencePreloadToMainPayload({
                type: 'chunk',
                seq: 0,
            }),
        ).toBe(false);
        expect(
            isPdfPersistencePreloadToMainPayload({
                type: 'chunk',
                seq: '0',
                bytes: new Uint8Array([1]),
            }),
        ).toBe(false);
        expect(isPdfPersistencePreloadToMainPayload({ type: 'future' })).toBe(false);
    });

    it('rejects a chunk with a fractional sequence number', () => {
        expect(isPdfPersistencePreloadToMainPayload({ type: 'chunk', seq: 0.5, bytes: Uint8Array.of(1) })).toBe(false);
    });

    it.each([
        [64, true],
        [65, false],
        [66, false],
    ])('decodes a chunk under %i MessagePort wrappers (accepted=%s)', (depth, accepted) => {
        const chunk = { type: 'chunk', seq: 0, bytes: Uint8Array.of(1) };
        const normalized = normalizePdfPersistencePreloadToMainPayload(wrapMessageEventPayload(chunk, depth));
        expect(isPdfPersistencePreloadToMainPayload(normalized)).toBe(accepted);
        if (accepted) {
            expect(normalized).toEqual(chunk);
        }
    });

    it('retains a complete frame carrying data shaped like a cancel frame', () => {
        const complete = { type: 'complete', data: { type: 'cancel' } };
        expect(normalizePdfPersistencePreloadToMainPayload(complete)).toEqual(complete);
    });

    it('unwraps Electron MessagePort event wrappers without recursing through cycles', () => {
        expect(normalizePdfPersistencePreloadToMainPayload(wrapMessageEventPayload({ type: 'complete' }, 8))).toEqual({ type: 'complete' });

        const cyclicMessage: {
            data: unknown;
            ports: unknown[];
        } = {
            data: null,
            ports: [],
        };
        cyclicMessage.data = cyclicMessage;

        expect(normalizePdfPersistencePreloadToMainPayload(cyclicMessage)).toBe(cyclicMessage);
    });
});
