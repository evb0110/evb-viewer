import { describe, expect, it } from 'vitest';
import { AGENT_PLATFORM_FEATURE } from '@contracts/agentPlatformFeature';
import { DJVU_PLATFORM_FEATURE } from '@contracts/djvuPlatformFeature';
import { DOCUMENT_FILES_PLATFORM_FEATURE, DOCUMENT_OPEN_PLATFORM_FEATURE } from '@contracts/documentsPlatformFeature';
import { OCR_PLATFORM_FEATURE } from '@contracts/ocrPlatformFeature';
import { PDF_DECRYPT_PASSWORD_MAX_BYTES } from '@contracts/pdfDecryptSchemas';

const AGENT_CHANNELS = AGENT_PLATFORM_FEATURE.invokeChannels;
const AGENT_IPC_CODECS = AGENT_PLATFORM_FEATURE.ipcCodecs;
const DJVU_CHANNELS = DJVU_PLATFORM_FEATURE.invokeChannels;
const DJVU_IPC_CODECS = DJVU_PLATFORM_FEATURE.ipcCodecs;
const OCR_CHANNELS = OCR_PLATFORM_FEATURE.invokeChannels;
const OCR_IPC_CODECS = OCR_PLATFORM_FEATURE.ipcCodecs;
const djvuCodec = (channel: string) => DJVU_IPC_CODECS[channel]!;
const agentCodec = (channel: string) => AGENT_IPC_CODECS[channel]!;
const ocrCodec = (channel: string) => OCR_IPC_CODECS[channel]!;
const validStagedArtifact = {
    receiptVersion: 1 as const,
    artifactKind: 'pdf' as const,
    path: '/tmp/staged.pdf',
    size: 512,
    sha256: 'a'.repeat(64),
    fileIdentity: {
        platform: 'posix' as const,
        deviceId: '1',
        inode: '2',
    },
    validations: {
        structureCheck: false,
        tailCheck: false,
        semanticCheck: false,
        fsynced: false,
    },
    leaseId: 'lease-1',
    revision: null,
};

describe('feature IPC codec maps', () => {
    it('preserves typed native mutation fallback errors and rejects unknown codes', () => {
        const codec =
            DOCUMENT_FILES_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.applyPdfNativeMutationsToWorkingCopy];
        const fallback = {
            applied: false,
            validation: null,
            error: {
                code: 'too-large',
                message: 'Native mutation input exceeds limits',
            },
        } as const;

        expect(codec?.decodeResult(fallback)).toEqual(fallback);
        expect(() =>
            codec?.decodeResult({
                ...fallback,
                error: {
                    code: 'future-native-code',
                    message: 'Unknown native mutation failure',
                },
            }),
        ).toThrow('invalid native PDF save result');
    });

    it('preserves why a native mutation refused and rejects unknown refusals', () => {
        const codec =
            DOCUMENT_FILES_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.applyPdfNativeMutationsToWorkingCopy];
        const refusal = {
            applied: false,
            validation: null,
            reason: 'source-unavailable',
            error: {
                code: 'native-failure',
                message: 'The document as it was opened is no longer available',
            },
        } as const;

        expect(codec?.decodeResult(refusal)).toEqual(refusal);
        expect(() => codec?.decodeResult({ ...refusal, reason: 'future-refusal' })).toThrow();
    });

    it('preserves only an affirmative native mutation postcondition proof', () => {
        const codec =
            DOCUMENT_FILES_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.applyPdfNativeMutationsToWorkingCopy];
        const verified = {
            applied: true,
            validation: {
                isValid: true,
                tool: 'native',
                errors: [],
                warnings: [],
            },
            nativeMutationPostconditionsVerified: true,
        } as const;

        expect(codec?.decodeResult(verified)).toEqual(verified);
        expect(() =>
            codec?.decodeResult({
                ...verified,
                nativeMutationPostconditionsVerified: false,
            }),
        ).toThrow('invalid native PDF save result');
    });

    it('validates exact first-page opening geometry at the IPC boundary', () => {
        const validGeometry = {
            pageNumber: 1,
            pageCount: 431,
            width: 612,
            height: 792,
            rotation: 90,
            widestPageWidth: 792,
            tallestPageHeight: 792,
            size: 28_000_000,
            modifiedAt: 1_720_000_000_000,
        };
        expect(
            DOCUMENT_FILES_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.getPdfOpeningGeometry].decodeResult(
                validGeometry,
            ),
        ).toEqual(validGeometry);
        expect(() =>
            DOCUMENT_FILES_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.getPdfOpeningGeometry].decodeResult({
                ...validGeometry,
                widestPageWidth: 500,
            }),
        ).toThrow('invalid PDF opening geometry result');
        expect(() =>
            DOCUMENT_FILES_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.getPdfOpeningGeometry].decodeResult({
                ...validGeometry,
                tallestPageHeight: 700,
            }),
        ).toThrow('invalid PDF opening geometry result');
        expect(
            DOCUMENT_OPEN_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_OPEN_PLATFORM_FEATURE.invokeChannels.openDocumentDirect].decodeResult({
                kind: 'pdf',
                workingPath: '/managed/scan.pdf',
                originalPath: '/documents/scan.pdf',
            }),
        ).toEqual({
            kind: 'pdf',
            workingPath: '/managed/scan.pdf',
            originalPath: '/documents/scan.pdf',
        });
        expect(
            DOCUMENT_OPEN_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_OPEN_PLATFORM_FEATURE.invokeChannels.openDocumentDirect].decodeResult({
                kind: 'pdf-needs-password',
                originalPath: '/documents/scan.pdf',
            }),
        ).toEqual({
            kind: 'pdf-needs-password',
            originalPath: '/documents/scan.pdf',
        });
        expect(
            DOCUMENT_OPEN_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_OPEN_PLATFORM_FEATURE.invokeChannels.openDocumentDirect].decodeResult({
                kind: 'pdf-unsupported-encryption',
                originalPath: '/documents/scan.pdf',
            }),
        ).toEqual({
            kind: 'pdf-unsupported-encryption',
            originalPath: '/documents/scan.pdf',
        });
        expect(
            DOCUMENT_OPEN_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_OPEN_PLATFORM_FEATURE.invokeChannels.openDocumentDirect].decodeArgs([
                '/documents/scan.pdf',
                { password: 'correct-password' },
            ]),
        ).toEqual(['/documents/scan.pdf', { password: 'correct-password' }]);
        expect(
            DOCUMENT_OPEN_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_OPEN_PLATFORM_FEATURE.invokeChannels.openDocumentDirect].decodeArgs([
                '/documents/scan.pdf',
                { recordRecent: false },
            ]),
        ).toEqual(['/documents/scan.pdf', { recordRecent: false }]);
        expect(
            DOCUMENT_OPEN_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_OPEN_PLATFORM_FEATURE.invokeChannels.openDocumentDirect].decodeArgs([
                '/documents/scan.pdf',
                undefined,
            ]),
        ).toEqual(['/documents/scan.pdf']);
        expect(() =>
            DOCUMENT_OPEN_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_OPEN_PLATFORM_FEATURE.invokeChannels.openDocumentDirect].decodeArgs([
                '/documents/scan.pdf',
                { recordRecent: 'no' },
            ]),
        ).toThrow();
        expect(() =>
            DOCUMENT_OPEN_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_OPEN_PLATFORM_FEATURE.invokeChannels.openDocumentDirect].decodeArgs([
                '/documents/scan.pdf',
                { recordRecent: false, extra: true },
            ]),
        ).toThrow();
        expect(() =>
            DOCUMENT_OPEN_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_OPEN_PLATFORM_FEATURE.invokeChannels.openDocumentDirect].decodeArgs([
                '/documents/scan.pdf',
                'correct-password',
            ]),
        ).toThrow();
        for (const notARequest of [[], new Map(), null]) {
            expect(() =>
                DOCUMENT_OPEN_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_OPEN_PLATFORM_FEATURE.invokeChannels.openDocumentDirect].decodeArgs([
                    '/documents/scan.pdf',
                    notARequest,
                ]),
            ).toThrow();
        }
        expect(() =>
            DOCUMENT_OPEN_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_OPEN_PLATFORM_FEATURE.invokeChannels.openDocumentDirect].decodeArgs([
                '/documents/scan.pdf',
                { password: 'x'.repeat(PDF_DECRYPT_PASSWORD_MAX_BYTES + 1) },
            ]),
        ).toThrow(`password exceeds the ${PDF_DECRYPT_PASSWORD_MAX_BYTES}-byte limit`);
        const multibytePassword = '🔒'.repeat(Math.ceil((PDF_DECRYPT_PASSWORD_MAX_BYTES + 1) / 4));
        expect(multibytePassword.length).toBeLessThan(PDF_DECRYPT_PASSWORD_MAX_BYTES);
        expect(() =>
            DOCUMENT_OPEN_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_OPEN_PLATFORM_FEATURE.invokeChannels.openDocumentDirect].decodeArgs([
                '/documents/scan.pdf',
                { password: multibytePassword },
            ]),
        ).toThrow(`password exceeds the ${PDF_DECRYPT_PASSWORD_MAX_BYTES}-byte limit`);
        expect(() =>
            DOCUMENT_OPEN_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_OPEN_PLATFORM_FEATURE.invokeChannels.openDocumentDirect].decodeResult({
                kind: 'pdf-needs-password',
                originalPath: '',
            }),
        ).toThrow('invalid encrypted PDF open-file result');
        expect(() =>
            DOCUMENT_FILES_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.getPdfOpeningGeometry].decodeResult({
                ...validGeometry,
                pageNumber: 2,
            }),
        ).toThrow('invalid PDF opening geometry result');
        expect(() =>
            DOCUMENT_FILES_PLATFORM_FEATURE.ipcCodecs[DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.getPdfOpeningGeometry].decodeResult({
                ...validGeometry,
                rotation: 45,
            }),
        ).toThrow('invalid PDF opening geometry result');
    });

    it('rejects malformed staged artifact receipts at the IPC boundary', () => {
        const malformedArtifact = {
            ...validStagedArtifact,
            validations: {
                ...validStagedArtifact.validations,
                structureCheck: true,
            },
        };

        expect(() =>
            DOCUMENT_FILES_PLATFORM_FEATURE.ipcCodecs[
                DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.applyPdfNativeMutationsToWorkingCopy
            ].decodeResult({
                applied: true,
                validation: null,
                stagedOutput: malformedArtifact,
            }),
        ).toThrow('invalid staged native PDF output');
        expect(() =>
            DOCUMENT_FILES_PLATFORM_FEATURE.ipcCodecs[
                DOCUMENT_FILES_PLATFORM_FEATURE.invokeChannels.commitStagedPdfNativeMutations
            ].decodeArgs(['/tmp/working.pdf', malformedArtifact]),
        ).toThrow('typed staged artifact');
    });

    it('rejects oversized renderer collections before handler dispatch', () => {
        expect(() =>
            agentCodec(AGENT_CHANNELS.sendAssistantMessage).decodeArgs([
                {
                    text: 'inspect',
                    scope: {
                        kind: 'document',
                        key: 'document:a',
                        title: 'a.pdf',
                    },
                    selection: {
                        instanceId: 'codex',
                        model: 'gpt-5.4',
                        effort: 'high',
                        speedMode: 'standard',
                    },
                    attachments: Array.from({ length: 9 }, () => ({})),
                },
            ]),
        ).toThrow('assistant attachments exceeds maximum item count (8)');

        expect(() =>
            djvuCodec(DJVU_CHANNELS.printDjvuPath).decodeArgs([
                '/tmp/a.djvu',
                {
                    orientation: 'auto',
                    pageNumbers: Array.from({ length: 100_001 }, (_, index) => index + 1),
                    viewMode: 'single',
                },
            ]),
        ).toThrow('pageNumbers exceeds maximum item count (100000)');

        expect(() =>
            ocrCodec(OCR_CHANNELS.createSearchablePdf).decodeArgs(['/tmp/a.pdf', Array.from({ length: 100_001 }), 'request-1']),
        ).toThrow('pages exceeds maximum size (100000)');
    });
});
