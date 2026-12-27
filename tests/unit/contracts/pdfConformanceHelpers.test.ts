import {
    getPdfLosslessOptimizationSkipReason,
    getPdfOptimizeRefusalReason,
    hasOnlyStandardPdfTrailerKeys,
    scanPdfMarkerEvidence,
    PDF_CONFORMANCE_MARKER_SCAN_CHUNK_BYTES,
    createPdfConformanceProfile,
} from '@pdf-core/pdfConformanceHelpers';
import { describe, expect, it } from 'vitest';
import { createDefaultPdfConformanceProfile } from '@pdf-core';

describe('PDF conformance contract helpers', () => {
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

    it('detects private trailer keys across classic trailers, XRef streams, hex-escaped names, /Prev updates, and /XRefStm hybrids', async () => {
        const enc = new TextEncoder();
        const buildClassicPdf = (extraTrailerEntries = '') => {
            const parts: string[] = ['%PDF-1.4\n'];
            const offsets: number[] = [];
            const pushObj = (body: string) => {
                offsets.push(parts.join('').length);
                parts.push(body);
            };
            pushObj('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n');
            pushObj('2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n');
            const xrefOffset = parts.join('').length;
            parts.push('xref\n0 3\n0000000000 65535 f \n');
            for (const off of offsets) {
                parts.push(`${String(off).padStart(10, '0')} 00000 n \n`);
            }
            parts.push(`trailer\n<< /Size 3 /Root 1 0 R /ID [<01><02>] ${extraTrailerEntries}>>\nstartxref\n${xrefOffset}\n%%EOF\n`);
            return { bytes: enc.encode(parts.join('')), xrefOffset };
        };

        const buildXrefStreamPdf = (extraDictEntries = '') => {
            const parts: string[] = ['%PDF-1.5\n'];
            parts.push('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n');
            parts.push('2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n');
            const xrefOffset = parts.join('').length;
            parts.push(
                `3 0 obj\n<< /Type /XRef /Size 4 /W [1 2 1] /Root 1 0 R /Length 4 ${extraDictEntries}>>\nstream\n\x00\x00\x00\x00\nendstream\nendobj\n`,
            );
            parts.push(`startxref\n${xrefOffset}\n%%EOF\n`);
            return enc.encode(parts.join(''));
        };

        const standardClassic = buildClassicPdf();
        await expect(hasOnlyStandardPdfTrailerKeys(standardClassic.bytes)).resolves.toBe(true);
        await expect(hasOnlyStandardPdfTrailerKeys(new Blob([standardClassic.bytes]))).resolves.toBe(true);
        await expect(hasOnlyStandardPdfTrailerKeys(buildXrefStreamPdf())).resolves.toBe(true);

        // Private keys in classic trailer, hex-escaped name, and XRef stream must return false.
        await expect(hasOnlyStandardPdfTrailerKeys(buildClassicPdf('/VendorTag (keep-me) ').bytes)).resolves.toBe(false);
        await expect(hasOnlyStandardPdfTrailerKeys(buildClassicPdf('/#56endorTag 1 ').bytes)).resolves.toBe(false);
        await expect(hasOnlyStandardPdfTrailerKeys(buildXrefStreamPdf('/PrivateAppMeta << /Nested 1 >> '))).resolves.toBe(false);

        // Incremental update whose latest trailer is standard must still follow /Prev and catch private keys in an earlier trailer.
        const baseWithPrivate = buildClassicPdf('/ArchiveCustody (v1) ');
        const baseText = new TextDecoder('latin1').decode(baseWithPrivate.bytes);
        const secondXrefOffset = baseWithPrivate.bytes.byteLength;
        const incremental = enc.encode(
            `${baseText}xref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size 3 /Root 1 0 R /Prev ${baseWithPrivate.xrefOffset} >>\nstartxref\n${secondXrefOffset}\n%%EOF\n`,
        );
        await expect(hasOnlyStandardPdfTrailerKeys(incremental)).resolves.toBe(false);

        // Hybrid PDF whose classic trailer references /XRefStm carrying a private key must return false.
        const hybridParts: string[] = ['%PDF-1.5\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n'];
        const xrefStmOffset = hybridParts.join('').length;
        hybridParts.push(
            '3 0 obj\n<< /Type /XRef /Size 4 /W [1 2 1] /Root 1 0 R /Length 4 /HybridPrivate 1 >>\nstream\n\x00\x00\x00\x00\nendstream\nendobj\n',
        );
        const classicXrefOffset = hybridParts.join('').length;
        hybridParts.push(
            `xref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size 4 /Root 1 0 R /XRefStm ${xrefStmOffset} >>\nstartxref\n${classicXrefOffset}\n%%EOF\n`,
        );
        await expect(hasOnlyStandardPdfTrailerKeys(enc.encode(hybridParts.join('')))).resolves.toBe(false);

        // Non-PDF or truncated inputs fail closed.
        await expect(hasOnlyStandardPdfTrailerKeys(enc.encode('not a pdf'))).resolves.toBe(false);
        await expect(hasOnlyStandardPdfTrailerKeys(enc.encode('%PDF-1.7\n%%EOF\n'))).resolves.toBe(false);
    });
});
