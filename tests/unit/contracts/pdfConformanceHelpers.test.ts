import { parseQpdfPageCount, shouldKeepPdfOptimizationCandidate } from '@pdf-core/qpdfCommands';
import {
    getPdfLosslessOptimizationSkipReason,
    getPdfOptimizeRefusalReason,
    scanPdfMarkerEvidence,
    PDF_CONFORMANCE_MARKER_SCAN_CHUNK_BYTES,
    createPdfConformanceProfile,
} from '@pdf-core/pdfConformanceHelpers';
import { describe, expect, it } from 'vitest';
import { createDefaultPdfConformanceProfile } from '@pdf-core';

describe('PDF conformance contract helpers', () => {
    it('keeps only a nonempty, valid and strictly smaller optimization candidate', () => {
        const valid = {
            isValid: true,
            tool: 'native' as const,
            errors: [],
            warnings: [],
        };
        const invalid = {
            ...valid,
            isValid: false,
            errors: ['damaged'],
        };
        expect([
            shouldKeepPdfOptimizationCandidate(100, 99, valid),
            shouldKeepPdfOptimizationCandidate(100, 100, valid),
            shouldKeepPdfOptimizationCandidate(100, 101, valid),
            shouldKeepPdfOptimizationCandidate(100, 0, valid),
            shouldKeepPdfOptimizationCandidate(100, 99, invalid),
        ]).toEqual([true, false, false, false, false]);
    });

    it('keeps ordered exclusions and permits tagged PDFs and ordinary forms', () => {
        const profile = {
            ...createDefaultPdfConformanceProfile(),
            isTagged: true,
            hasAcroForm: true,
        };
        expect(getPdfLosslessOptimizationSkipReason(profile)).toBeNull();
        profile.hasXfa = true;
        expect(getPdfLosslessOptimizationSkipReason(profile)).toBe('XFA PDF');
        profile.pdfaLevel = 'PDF/A-2B';
        expect(getPdfLosslessOptimizationSkipReason(profile)).toBe('PDF/A-2B PDF');
        profile.isEncrypted = true;
        expect(getPdfLosslessOptimizationSkipReason(profile)).toBe('encrypted PDF');
        profile.isSigned = true;
        expect(getPdfLosslessOptimizationSkipReason(profile)).toBe('signed PDF');
    });

    it('permits PDF/A in Optimize PDF only when allowRemovePdfa is true while still refusing signed, encrypted, and XFA', () => {
        const pdfaOnly = {
            ...createDefaultPdfConformanceProfile(),
            pdfaLevel: 'PDF/A-3B',
        };
        expect(getPdfOptimizeRefusalReason(pdfaOnly)).toBe('PDF/A-3B PDF');
        expect(getPdfOptimizeRefusalReason(pdfaOnly, { allowRemovePdfa: false })).toBe('PDF/A-3B PDF');
        expect(getPdfOptimizeRefusalReason(pdfaOnly, { allowRemovePdfa: true })).toBeNull();

        expect(getPdfOptimizeRefusalReason({ ...pdfaOnly, hasXfa: true }, { allowRemovePdfa: true })).toBe('XFA PDF');
        expect(getPdfOptimizeRefusalReason({ ...pdfaOnly, isEncrypted: true }, { allowRemovePdfa: true })).toBe('encrypted PDF');
        expect(getPdfOptimizeRefusalReason({ ...pdfaOnly, isSigned: true }, { allowRemovePdfa: true })).toBe('signed PDF');
    });

    it('handles /Encrypted boundary splits, split PDF/A tags, and PDF/A-4 without conformance', () => {
        const enc = new TextEncoder();
        // `/Encrypted` split right after `/Encrypt` at the chunk edge must not false-positive.
        const encryptedWord = new Uint8Array(PDF_CONFORMANCE_MARKER_SCAN_CHUNK_BYTES + 64);
        encryptedWord.fill(0x20);
        encryptedWord.set(enc.encode('/Encrypted'), PDF_CONFORMANCE_MARKER_SCAN_CHUNK_BYTES - '/Encrypt'.length);
        expect(scanPdfMarkerEvidence(encryptedWord)).toEqual({
            isEncrypted: false,
            pdfaLevel: null,
        });

        // `<pdfaid:part>` in chunk 0 and `<pdfaid:conformance>` in chunk 1 combine cleanly.
        const splitPdfa = new Uint8Array(PDF_CONFORMANCE_MARKER_SCAN_CHUNK_BYTES + 256);
        splitPdfa.fill(0x20);
        splitPdfa.set(enc.encode('<pdfaid:part>2</pdfaid:part>'), 100);
        splitPdfa.set(enc.encode('<pdfaid:conformance>b</pdfaid:conformance>'), PDF_CONFORMANCE_MARKER_SCAN_CHUNK_BYTES + 64);
        expect(scanPdfMarkerEvidence(splitPdfa)).toEqual({
            isEncrypted: false,
            pdfaLevel: 'PDF/A-2B',
        });

        // PDF/A-4 omits `<pdfaid:conformance>`.
        expect(scanPdfMarkerEvidence(enc.encode('<pdfaid:part>4</pdfaid:part>'))).toEqual({
            isEncrypted: false,
            pdfaLevel: 'PDF/A-4',
        });

        // Long whitespace (>9,000 spaces) straddling the 4 MiB boundary still matches.
        const longWs = new Uint8Array(PDF_CONFORMANCE_MARKER_SCAN_CHUNK_BYTES + 16_384);
        longWs.fill(0x20);
        longWs.set(
            enc.encode(`<pdfaid:part>${' '.repeat(9_500)}2</pdfaid:part><pdfaid:conformance>b</pdfaid:conformance>`),
            PDF_CONFORMANCE_MARKER_SCAN_CHUNK_BYTES - 7_000,
        );
        expect(scanPdfMarkerEvidence(longWs)).toEqual({
            isEncrypted: false,
            pdfaLevel: 'PDF/A-2B',
        });

        // Oversized (>256 byte) malformed token is ignored cleanly; Windows-1252 0x9A matches Š.
        expect(scanPdfMarkerEvidence(enc.encode(`<pdfaid:part>${'X'.repeat(65_536)}</pdfaid:part>`))).toEqual({
            isEncrypted: false,
            pdfaLevel: null,
        });
        const win1252 = new Uint8Array([
            ...enc.encode('<pdfaid:part>2</pdfaid:part><pdfaid:conformance>'),
            0x9a,
            ...enc.encode('</pdfaid:conformance>'),
        ]);
        expect(scanPdfMarkerEvidence(win1252)).toEqual({
            isEncrypted: false,
            pdfaLevel: 'PDF/A-2\u0160',
        });
    });

    it('uses authoritative structural encryption and PDF/A facts without marker OR-ing', () => {
        const structuralFacts = {
            isSigned: false,
            isEncrypted: false,
            isTagged: true,
            hasAcroForm: true,
            hasXfa: false,
            pdfaLevel: null,
        };

        expect(createPdfConformanceProfile(structuralFacts)).toEqual({
            ...structuralFacts,
            pdfaLevel: null,
            canIncrementalSave: true,
            saveRestrictions: ['tagged_pdf_requires_structure_preservation'],
        });
        expect(
            createPdfConformanceProfile({
                ...structuralFacts,
                isEncrypted: true,
                pdfaLevel: 'PDF/A-2B',
            }),
        ).toEqual({
            ...structuralFacts,
            isEncrypted: true,
            pdfaLevel: 'PDF/A-2B',
            canIncrementalSave: false,
            saveRestrictions: [
                'encrypted_document_requires_preservation',
                'tagged_pdf_requires_structure_preservation',
                'pdfa_preservation_required:PDF/A-2B',
                'incremental_save_not_supported',
            ],
        });
    });

    it('reads an empty signature field as unsigned for Save and Optimize alike', () => {
        const profile = createPdfConformanceProfile({
            isSigned: false,
            isEncrypted: false,
            isTagged: false,
            hasAcroForm: true,
            hasXfa: false,
            pdfaLevel: null,
        });

        expect(profile.isSigned).toBe(false);
        expect(profile.saveRestrictions).toEqual([]);
        expect(getPdfLosslessOptimizationSkipReason(profile)).toBeNull();
    });

    it('distinguishes true 0 page count from positive counts and malformed qpdf output', () => {
        expect(parseQpdfPageCount('0\n')).toBe(0);
        expect(parseQpdfPageCount('1')).toBe(1);
        expect(parseQpdfPageCount('42\r\n')).toBe(42);
        expect(parseQpdfPageCount('00')).toBeNull();
        expect(parseQpdfPageCount('01')).toBeNull();
        expect(parseQpdfPageCount('-1')).toBeNull();
        expect(parseQpdfPageCount('1.5')).toBeNull();
        expect(parseQpdfPageCount('not-a-number')).toBeNull();
        expect(parseQpdfPageCount('')).toBeNull();
    });
});
