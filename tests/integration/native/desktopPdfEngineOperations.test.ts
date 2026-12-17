import { execFileSync, spawnSync } from 'node:child_process';
import {
    access,
    mkdir,
    mkdtemp,
    open,
    readdir,
    readFile,
    rm,
    stat,
    writeFile,
} from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { deflateSync } from 'node:zlib';
import * as v from 'valibot';
import { PDFDocument, StandardFonts, rgb } from 'pdf-lib';
import {
    afterAll,
    afterEach,
    describe,
    expect,
    it,
} from 'vitest';
import { requirePageIndex } from '@contracts/pageNumbers';
import { runDesktopEngine, shutdownDesktopEngine } from '@electron/engine';
import { analyzePdfConformancePath } from '@electron/features/documents/main/pdfConformancePathAnalysis';
import { createPdfConformanceProfile, scanPdfMarkerEvidence } from '@pdf-core/pdfConformanceHelpers';

const TIMEOUT_MS = 120_000;

const PAGE_GEOMETRY_SCHEMA = v.object({
    mediaBox: v.object({ width: v.number(), height: v.number() }),
    cropBox: v.nullable(v.object({ width: v.number(), height: v.number() })),
});

const CONFORMANCE_FACTS_SCHEMA = v.object({
    isSigned: v.boolean(),
    isEncrypted: v.boolean(),
    isTagged: v.boolean(),
    hasAcroForm: v.boolean(),
    hasXfa: v.boolean(),
    hasAcroFormFields: v.nullable(v.boolean()),
    needsRendering: v.nullable(v.boolean()),
    pdfaLevel: v.nullable(v.string()),
    pdfaMetadataReason: v.picklist(['present', 'absent', 'no-claim', 'too-large', 'malformed']),
});

async function createMultiPagePdf(filePath: string, pageCount: number) {
    const document = await PDFDocument.create();
    const font = await document.embedFont(StandardFonts.Helvetica);
    for (let i = 0; i < pageCount; i += 1) {
        const page = document.addPage([612, 792]);
        page.drawText(`Page ${i + 1}`, {
            color: rgb(0.1, 0.1, 0.1),
            font,
            size: 18,
            x: 72,
            y: 720,
        });
    }
    await writeFile(filePath, await document.save());
}

async function createSparsePdf(filePath: string, payloadBytes: number) {
    const handle = await open(filePath, 'w');
    try {
        const enc = (text: string) => Buffer.from(text, 'latin1');
        let pos = 0;
        const offsets: number[] = [0];
        const writeAtCursor = async (buf: Buffer) => {
            await handle.write(buf, 0, buf.byteLength, pos);
            pos += buf.byteLength;
        };
        await writeAtCursor(enc('%PDF-1.7\n%\xE2\xE3\xCF\xD3\n'));
        offsets[1] = pos;
        await writeAtCursor(enc('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n'));
        offsets[2] = pos;
        await writeAtCursor(enc('2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n'));
        offsets[3] = pos;
        await writeAtCursor(enc('3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>\nendobj\n'));
        offsets[4] = pos;
        await writeAtCursor(enc(`4 0 obj\n<< /Length ${payloadBytes} >>\nstream\n`));
        pos += payloadBytes;
        await writeAtCursor(enc('\nendstream\nendobj\n'));
        const xrefStart = pos;
        let xref = `xref\n0 ${offsets.length}\n0000000000 65535 f \n`;
        for (let i = 1; i < offsets.length; i += 1) {
            xref += `${String(offsets[i]).padStart(10, '0')} 00000 n \n`;
        }
        xref += `trailer\n<< /Size ${offsets.length} /Root 1 0 R >>\nstartxref\n${xrefStart}\n%%EOF\n`;
        await writeAtCursor(enc(xref));
        return pos;
    } finally {
        await handle.close();
    }
}

function encryptWithExternalQpdf(
    inputPath: string,
    outputPath: string,
    userPassword: string,
    ownerPassword: string,
    options: { disableObjectStreams?: boolean } = {},
) {
    const args = [
        ...(options.disableObjectStreams ? ['--object-streams=disable'] : []),
        '--encrypt',
        userPassword,
        ownerPassword,
        '256',
        '--',
        inputPath,
        outputPath,
    ];
    execFileSync('qpdf', args, { encoding: 'utf8' });
}

function checkWithExternalQpdf(filePath: string) {
    const probe = spawnSync('qpdf', ['--version'], { stdio: 'ignore' });
    if (probe.error !== undefined || probe.status !== 0) {
        return;
    }
    const check = spawnSync('qpdf', ['--check', filePath], { encoding: 'utf8' });
    expect(check.status, check.stderr + check.stdout).toBe(0);
}

describe('desktop evb-engine PDF operations integration', () => {
    let tempRoot = '';

    afterEach(async () => {
        if (tempRoot) {
            await rm(tempRoot, {
                force: true,
                recursive: true,
            });
            tempRoot = '';
        }
    });

    afterAll(async () => {
        await shutdownDesktopEngine();
    });

    it('enforces u32 bounds, crop parity, and immediate AbortSignal cancellation', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-desktop-engine-ops-guards-'));
        const inputPdf = join(tempRoot, 'input.pdf');
        await createMultiPagePdf(inputPdf, 2);

        // Page numbers must reject values above u32::MAX.
        await expect(
            runDesktopEngine(
                { kind: 'pdf-operation', options: { operation: 'getPageGeometry', pages: [4_294_967_297] } },
                [inputPdf],
            ),
        ).rejects.toMatchObject({ code: 'invalid-request' });

        // cropFile & removeCropFile parity.
        const croppedPdf = join(tempRoot, 'cropped.pdf');
        const uncroppedPdf = join(tempRoot, 'uncropped.pdf');
        await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'cropFile',
                    afterPage: 0,
                    pages: [1],
                    payload: { top: 36, bottom: 36, left: 36, right: 36 },
                },
            },
            [inputPdf],
            { outputPath: croppedPdf },
        );
        const croppedGeom = v.parse(
            PAGE_GEOMETRY_SCHEMA,
            (
                await runDesktopEngine(
                    { kind: 'pdf-operation', options: { operation: 'getPageGeometry', pages: [1] } },
                    [croppedPdf],
                )
            ).report.data,
        );
        expect(croppedGeom.cropBox?.width).toBeCloseTo(612 - 72, 1);
        expect(croppedGeom.cropBox?.height).toBeCloseTo(792 - 72, 1);

        await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'removeCropFile',
                    pages: [1],
                },
            },
            [croppedPdf],
            { outputPath: uncroppedPdf },
        );
        const uncroppedGeom = v.parse(
            PAGE_GEOMETRY_SCHEMA,
            (
                await runDesktopEngine(
                    { kind: 'pdf-operation', options: { operation: 'getPageGeometry', pages: [1] } },
                    [uncroppedPdf],
                )
            ).report.data,
        );
        expect(uncroppedGeom.cropBox).toBeNull();
        expect(uncroppedGeom.mediaBox.width).toBeCloseTo(612, 1);
        expect(uncroppedGeom.mediaBox.height).toBeCloseTo(792, 1);

        // Cold-start AbortSignal cancellation rejects immediately and leaves the engine healthy for the next call.
        await shutdownDesktopEngine();
        const controller = new AbortController();
        const abortReason = new Error('Canceled cold engine call');
        const pending = runDesktopEngine(
            { kind: 'pdf-operation', options: { operation: 'getPageGeometry', pages: [1] } },
            [inputPdf],
            { signal: controller.signal },
        );
        controller.abort(abortReason);
        await expect(pending).rejects.toBe(abortReason);

        const recovered = v.parse(
            PAGE_GEOMETRY_SCHEMA,
            (
                await runDesktopEngine(
                    { kind: 'pdf-operation', options: { operation: 'getPageGeometry', pages: [1] } },
                    [inputPdf],
                )
            ).report.data,
        );
        expect(recovered.mediaBox.width).toBeCloseTo(612, 1);
    }, TIMEOUT_MS);

    it('preserves encrypted source and existing output on decrypt failure and handles password edge cases', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-desktop-engine-decrypt-'));
        const plainPdf = join(tempRoot, 'plain.pdf');
        const encryptedPdf = join(tempRoot, 'encrypted.pdf');
        await createMultiPagePdf(plainPdf, 2);
        encryptWithExternalQpdf(plainPdf, encryptedPdf, 'secret123', 'owner456');
        const encrypted = await readFile(encryptedPdf);

        // Failed publication over an existing directory preserves both source and existing target contents.
        const blockedOutput = join(tempRoot, 'blocked.pdf');
        await mkdir(blockedOutput);
        await writeFile(join(blockedOutput, 'retained'), 'existing-content');
        await expect(
            runDesktopEngine(
                { kind: 'pdf-operation', options: { operation: 'decryptFile', payload: 'secret123' } },
                [encryptedPdf],
                { outputPath: blockedOutput },
            ),
        ).rejects.toThrow();
        expect(await readFile(encryptedPdf)).toEqual(encrypted);
        expect(await readFile(join(blockedOutput, 'retained'), 'utf8')).toBe('existing-content');

        // Plaintext PDF returns outcome 'opened' without touching a pre-existing output path.
        const preservedOut = join(tempRoot, 'preserved-out.pdf');
        await writeFile(preservedOut, 'pre-existing-content');
        const plainOpen = await runDesktopEngine(
            { kind: 'pdf-operation', options: { operation: 'decryptFile' } },
            [plainPdf],
            { outputPath: preservedOut },
        );
        expect(plainOpen.output).toBeNull();
        expect(plainOpen.report.data).toMatchObject({ outcome: 'opened' });
        expect(await readFile(preservedOut, 'utf8')).toBe('pre-existing-content');

        // Empty, UTF-8/NUL/CR/LF, and max-ceiling (4095-byte) passwords open plaintext without writing output.
        for (const password of ['', 'é\0\r\n\r', 'x'.repeat(4095)]) {
            const unusedOut = join(tempRoot, 'unused-plain.pdf');
            const res = await runDesktopEngine(
                { kind: 'pdf-operation', options: { operation: 'decryptFile', payload: password } },
                [plainPdf],
                { outputPath: unusedOut },
            );
            expect(res.output).toBeNull();
            expect(res.report.data).toMatchObject({ outcome: 'opened' });
            await expect(access(unusedOut)).rejects.toMatchObject({ code: 'ENOENT' });
        }

        // Over-ceiling (> 4096 bytes) password is rejected cleanly.
        await expect(
            runDesktopEngine(
                { kind: 'pdf-operation', options: { operation: 'decryptFile', payload: 'x'.repeat(4097) } },
                [plainPdf],
            ),
        ).rejects.toThrow(/ceiling/u);

        // Wrong password rejects with needs-password and writes no output.
        const wrongOut = join(tempRoot, 'wrong-out.pdf');
        await expect(
            runDesktopEngine(
                { kind: 'pdf-operation', options: { operation: 'decryptFile', payload: 'no' } },
                [encryptedPdf],
                { outputPath: wrongOut },
            ),
        ).rejects.toMatchObject({ code: 'needs-password' });
        await expect(access(wrongOut)).rejects.toMatchObject({ code: 'ENOENT' });

        // Correct password decrypts to a valid PDF while leaving the encrypted source untouched.
        const decryptedOut = join(tempRoot, 'decrypted.pdf');
        const decrypted = await runDesktopEngine(
            { kind: 'pdf-operation', options: { operation: 'decryptFile', payload: 'secret123' } },
            [encryptedPdf],
            { outputPath: decryptedOut },
        );
        expect(decrypted.output).toBe(decryptedOut);
        expect(decrypted.report.data).toMatchObject({ outcome: 'rewritten' });
        expect(await readFile(encryptedPdf)).toEqual(encrypted);
        const structure = await runDesktopEngine({ kind: 'pdf-structure', options: { kind: 'check' } }, [decryptedOut]);
        expect(structure.report).toEqual({ pageCount: 2, warnings: [] });
        checkWithExternalQpdf(decryptedOut);
    }, TIMEOUT_MS);

    it('returns authoritative structural catalog XMP and trailer encryption facts and keeps --markers-only parity', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-desktop-engine-conformance-'));

        const writeCustomPdf = async (
            fileName: string,
            options: {
                catalogExtra?: string;
                streamDictExtra?: string;
                streamBytes: Buffer;
                extraObjects?: Array<[number, Buffer]>;
            },
        ) => {
            const filePath = join(tempRoot, fileName);
            const enc = (text: string) => Buffer.from(text, 'latin1');
            const parts: Buffer[] = [];
            let pos = 0;
            const offsets = new Map<number, number>();
            const push = (buf: Buffer) => {
                parts.push(buf);
                pos += buf.byteLength;
            };
            push(enc('%PDF-1.7\n%\xE2\xE3\xCF\xD3\n'));
            offsets.set(1, pos);
            push(enc(`1 0 obj\n<< /Type /Catalog /Pages 2 0 R ${options.catalogExtra ?? '/Metadata 4 0 R'} >>\nendobj\n`));
            offsets.set(2, pos);
            push(enc('2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n'));
            offsets.set(3, pos);
            push(enc('3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n'));
            offsets.set(4, pos);
            push(
                enc(
                    `4 0 obj\n<< /Type /Metadata /Subtype /XML /Length ${options.streamBytes.byteLength} ${options.streamDictExtra ?? ''} >>\nstream\n`,
                ),
            );
            push(options.streamBytes);
            push(enc('\nendstream\nendobj\n'));
            for (const [id, body] of options.extraObjects ?? []) {
                offsets.set(id, pos);
                push(enc(`${id} 0 obj\n`));
                push(body);
                push(enc('\nendobj\n'));
            }
            const maxId = Math.max(...offsets.keys());
            const xrefStart = pos;
            let xref = `xref\n0 ${maxId + 1}\n0000000000 65535 f \n`;
            for (let i = 1; i <= maxId; i += 1) {
                const off = offsets.get(i);
                xref += off === undefined ? '0000000000 65535 f \n' : `${String(off).padStart(10, '0')} 00000 n \n`;
            }
            xref += `trailer\n<< /Size ${maxId + 1} /Root 1 0 R >>\nstartxref\n${xrefStart}\n%%EOF\n`;
            push(enc(xref));
            const fullBytes = Buffer.concat(parts);
            await writeFile(filePath, fullBytes);
            return { filePath, fullBytes };
        };

        const plainPdf = join(tempRoot, 'plain.pdf');
        await createMultiPagePdf(plainPdf, 2);

        const encryptedPdf = join(tempRoot, 'encrypted.pdf');
        encryptWithExternalQpdf(plainPdf, encryptedPdf, 'secret123', 'owner456', { disableObjectStreams: true });

        const plainXmp = Buffer.from(
            '<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/"><pdfaid:part>2</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance></rdf:Description></rdf:RDF></x:xmpmeta>',
            'utf8',
        );
        const attrXmp = Buffer.from(
            '<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/" pdfaid:part="2" pdfaid:conformance="b"/></rdf:RDF></x:xmpmeta>',
            'utf8',
        );
        const altPrefixXmp = Buffer.from(
            '<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pa="http://www.aiim.org/pdfa/ns/id/"><pa:part>3</pa:part><pa:conformance>u</pa:conformance></rdf:Description></rdf:RDF></x:xmpmeta>',
            'utf8',
        );
        const pdfa4Xmp = Buffer.from(
            '<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/"><pdfaid:part>4</pdfaid:part></rdf:Description></rdf:RDF></x:xmpmeta>',
            'utf8',
        );
        const overCapXmp = Buffer.alloc(2 * 1024 * 1024 + 64, 0x20);
        plainXmp.copy(overCapXmp, 0);

        const fixtures: Array<{
            label: string;
            filePath: string;
            expectedPdfa: string | null;
            expectedReason: string;
            expectedEncrypted: boolean;
        }> = [
            { label: 'plain', filePath: plainPdf, expectedPdfa: null, expectedReason: 'absent', expectedEncrypted: false },
            { label: 'encrypted', filePath: encryptedPdf, expectedPdfa: null, expectedReason: 'absent', expectedEncrypted: true },
            {
                label: 'xmp-plain',
                filePath: (await writeCustomPdf('xmp-plain.pdf', { streamBytes: plainXmp })).filePath,
                expectedPdfa: 'PDF/A-2B',
                expectedReason: 'present',
                expectedEncrypted: false,
            },
            {
                label: 'xmp-rdf-attributes',
                filePath: (await writeCustomPdf('xmp-rdf-attributes.pdf', { streamBytes: attrXmp })).filePath,
                expectedPdfa: 'PDF/A-2B',
                expectedReason: 'present',
                expectedEncrypted: false,
            },
            {
                label: 'xmp-flate',
                filePath: (
                    await writeCustomPdf('xmp-flate.pdf', {
                        streamDictExtra: '/Filter /FlateDecode',
                        streamBytes: deflateSync(plainXmp),
                    })
                ).filePath,
                expectedPdfa: 'PDF/A-2B',
                expectedReason: 'present',
                expectedEncrypted: false,
            },
            {
                label: 'xmp-alt-prefix',
                filePath: (await writeCustomPdf('xmp-alt-prefix.pdf', { streamBytes: altPrefixXmp })).filePath,
                expectedPdfa: 'PDF/A-3U',
                expectedReason: 'present',
                expectedEncrypted: false,
            },
            {
                label: 'xmp-pdfa4',
                filePath: (await writeCustomPdf('xmp-pdfa4.pdf', { streamBytes: pdfa4Xmp })).filePath,
                expectedPdfa: 'PDF/A-4',
                expectedReason: 'present',
                expectedEncrypted: false,
            },
            {
                label: 'xmp-orphan',
                filePath: (await writeCustomPdf('xmp-orphan.pdf', { catalogExtra: '', streamBytes: plainXmp })).filePath,
                expectedPdfa: null,
                expectedReason: 'absent',
                expectedEncrypted: false,
            },
            {
                label: 'xmp-over-2mib',
                filePath: (await writeCustomPdf('xmp-over-2mib.pdf', { streamBytes: overCapXmp })).filePath,
                expectedPdfa: null,
                expectedReason: 'too-large',
                expectedEncrypted: false,
            },
            {
                label: 'bad-acroform',
                filePath: (
                    await writeCustomPdf('bad-acroform.pdf', {
                        catalogExtra: '/AcroForm 17',
                        streamBytes: Buffer.from('', 'latin1'),
                    })
                ).filePath,
                expectedPdfa: null,
                expectedReason: 'absent',
                expectedEncrypted: false,
            },
            {
                label: 'unreachable-bad-object',
                filePath: (
                    await writeCustomPdf('unreachable-bad-object.pdf', {
                        catalogExtra: '',
                        streamBytes: Buffer.from('', 'latin1'),
                        extraObjects: [[5, Buffer.from('<< /Broken', 'latin1')]],
                    })
                ).filePath,
                expectedPdfa: null,
                expectedReason: 'absent',
                expectedEncrypted: false,
            },
            {
                label: 'encrypt-comment',
                filePath: (
                    await writeCustomPdf('encrypt-comment.pdf', {
                        catalogExtra: '',
                        streamBytes: Buffer.from('% /Encrypt 99 0 R\n', 'latin1'),
                    })
                ).filePath,
                expectedPdfa: null,
                expectedReason: 'absent',
                expectedEncrypted: false,
            },
        ];

        for (const fixture of fixtures) {
            const { report } = await runDesktopEngine(
                { kind: 'pdf-operation', options: { operation: 'conformance', afterPage: 0 } },
                [fixture.filePath],
            );
            const structuralFacts = v.parse(CONFORMANCE_FACTS_SCHEMA, report.data);
            expect(structuralFacts.pdfaMetadataReason, `${fixture.label}: metadata reason`).toBe(fixture.expectedReason);

            const expectedProfile = createPdfConformanceProfile(structuralFacts);
            const hostProfile = await analyzePdfConformancePath(fixture.filePath);

            expect(hostProfile, `profile mismatch on ${fixture.label}`).toEqual(expectedProfile);
            expect(hostProfile.pdfaLevel, `pdfaLevel mismatch on ${fixture.label}`).toBe(fixture.expectedPdfa);
            expect(hostProfile.isEncrypted, `isEncrypted mismatch on ${fixture.label}`).toBe(fixture.expectedEncrypted);
        }

        // Markers-only explicit fallback (afterPage bit 4) keeps parity with JS scanPdfMarkerEvidence across chunk boundaries.
        const rustChunkBytes = 4 * 1024 * 1024;
        const markerBuf = Buffer.alloc(rustChunkBytes + 256, 0x20);
        markerBuf.write('<pdfaid:part>2</pdfaid:part>', rustChunkBytes - 10, 'latin1');
        markerBuf.write('<pdfaid:conformance>u</pdfaid:conformance> /Encrypt 99 0 R', rustChunkBytes + 64, 'latin1');
        const markerFixture = await writeCustomPdf('markers-only-boundary.pdf', { catalogExtra: '', streamBytes: markerBuf });
        const markersOnly = (
            await runDesktopEngine(
                { kind: 'pdf-operation', options: { operation: 'conformance', afterPage: 4 } },
                [markerFixture.filePath],
            )
        ).report.data;
        expect(markersOnly).toEqual(scanPdfMarkerEvidence(markerFixture.fullBytes));

        // Corrupt-xref PDF whose /Encrypt and PDF/A markers sit only in a PDF comment:
        // after conformance-repair rebuilds xref, authoritative structural facts win (not raw comment markers).
        const corruptWithComment = join(tempRoot, 'corrupt-comment-markers.pdf');
        const corruptContent =
            '%PDF-1.7\n' +
            '% /Encrypt 4 0 R <pdfaid:part>2</pdfaid:part><pdfaid:conformance>b</pdfaid:conformance>\n' +
            '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n' +
            '2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n' +
            '3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n' +
            'xref\n0 4\n0000000000 65535 f \n0000000001 00000 n \n0000000002 00000 n \n0000000003 00000 n \n' +
            'trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n999999\n%%EOF\n';
        await writeFile(corruptWithComment, Buffer.from(corruptContent, 'latin1'));
        const corruptProfile = await analyzePdfConformancePath(corruptWithComment);
        expect(corruptProfile.isEncrypted).toBe(false);
        expect(corruptProfile.pdfaLevel).toBeNull();
    }, TIMEOUT_MS);

    it('preserves and mints distinct 16-byte trailer IDs across desktop engine restarts', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-desktop-engine-ids-'));

        const readTrailerIds = async (filePath: string): Promise<[string, string]> => {
            const raw = (await readFile(filePath)).toString('latin1');
            const matches = [...raw.matchAll(/\/ID\s*\[\s*<([0-9a-fA-F]+)>\s*<([0-9a-fA-F]+)>\s*\]/gu)];
            const match = matches.at(-1);
            expect(match, `expected /ID in trailer of ${filePath}`).toBeTruthy();
            return [match![1]!.toLowerCase(), match![2]!.toLowerCase()];
        };

        const srcId0 = '00112233445566778899aabbccddeeff';
        const srcId1 = 'fedcba9876543210fedcba9876543210';
        const enc = (text: string) => Buffer.from(text, 'latin1');
        const parts: Buffer[] = [];
        const offsets = new Map<number, number>();
        let pos = 0;
        const push = (chunk: Buffer) => {
            parts.push(chunk);
            pos += chunk.byteLength;
        };
        push(enc('%PDF-1.4\n%\xE2\xE3\xCF\xD3\n'));
        offsets.set(1, pos);
        push(enc('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n'));
        offsets.set(2, pos);
        push(enc('2 0 obj\n<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>\nendobj\n'));
        offsets.set(3, pos);
        push(enc('3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>\nendobj\n'));
        offsets.set(4, pos);
        push(enc('4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 100] >>\nendobj\n'));
        const xrefStart = pos;
        let xref = 'xref\n0 5\n0000000000 65535 f \n';
        for (let i = 1; i <= 4; i += 1) {
            xref += `${String(offsets.get(i)!).padStart(10, '0')} 00000 n \n`;
        }
        xref += `trailer\n<< /Size 5 /Root 1 0 R /ID [<${srcId0.toUpperCase()}><${srcId1.toUpperCase()}>] >>\nstartxref\n${xrefStart}\n%%EOF\n`;
        push(enc(xref));
        const sourcePath = join(tempRoot, 'id-source.pdf');
        await writeFile(sourcePath, Buffer.concat(parts));

        // Reorder preserves source ID[0] and mints a non-zero 16-byte ID[1].
        const reorderedPath = join(tempRoot, 'id-reordered.pdf');
        const reordered = await runDesktopEngine(
            { kind: 'pdf-operation', options: { operation: 'reorderPages', pages: [2, 1] } },
            [sourcePath],
            { outputPath: reorderedPath },
        );
        expect(reordered.output).toBe(reorderedPath);
        const [reordId0, reordId1] = await readTrailerIds(reorderedPath);
        expect(reordId0).toBe(srcId0);
        expect(reordId1).toMatch(/^[0-9a-f]{32}$/u);
        expect(reordId1).not.toBe('0'.repeat(32));
        expect(reordId1).not.toBe(srcId1);

        // Repeated extracts across fresh engine processes yield distinct non-zero 16-byte equal pairs.
        const extract1Path = join(tempRoot, 'id-extract-1.pdf');
        const extract2Path = join(tempRoot, 'id-extract-2.pdf');
        await runDesktopEngine(
            { kind: 'pdf-operation', options: { operation: 'extractPages', pages: [1] } },
            [sourcePath],
            { outputPath: extract1Path },
        );
        await shutdownDesktopEngine();
        await runDesktopEngine(
            { kind: 'pdf-operation', options: { operation: 'extractPages', pages: [1] } },
            [sourcePath],
            { outputPath: extract2Path },
        );
        const [ext1Id0, ext1Id1] = await readTrailerIds(extract1Path);
        const [ext2Id0, ext2Id1] = await readTrailerIds(extract2Path);
        expect(ext1Id0).toBe(ext1Id1);
        expect(ext2Id0).toBe(ext2Id1);
        expect(ext1Id0).toMatch(/^[0-9a-f]{32}$/u);
        expect(ext2Id0).toMatch(/^[0-9a-f]{32}$/u);
        expect(ext1Id0).not.toBe('0'.repeat(32));
        expect(ext2Id0).not.toBe('0'.repeat(32));
        expect(ext1Id0).not.toBe(srcId0);
        expect(ext2Id0).not.toBe(srcId0);
        expect(ext1Id0).not.toBe(ext2Id0);

        // Indirect /ID array and indirect first element preserve ID[0] across cropFile & saveMutations.
        const indId0 = '00ff01aa';
        const indId1 = '987654';
        const buildIndirectIdPdf = (indirectElement: boolean) => {
            const p: Buffer[] = [];
            const off = new Map<number, number>();
            let cur = 0;
            const add = (buf: Buffer) => {
                p.push(buf);
                cur += buf.byteLength;
            };
            add(enc('%PDF-1.4\n%\xE2\xE3\xCF\xD3\n'));
            off.set(1, cur);
            add(enc('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n'));
            off.set(2, cur);
            add(enc('2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n'));
            off.set(3, cur);
            add(enc('3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>\nendobj\n'));
            off.set(4, cur);
            const trailerId = indirectElement
                ? (add(enc(`4 0 obj\n<${indId0.toUpperCase()}>\nendobj\n`)), `[4 0 R <${indId1.toUpperCase()}>]`)
                : (add(enc(`4 0 obj\n[<${indId0.toUpperCase()}> <${indId1.toUpperCase()}>]\nendobj\n`)), '4 0 R');
            const xStart = cur;
            let x = 'xref\n0 5\n0000000000 65535 f \n';
            for (let i = 1; i <= 4; i += 1) {
                x += `${String(off.get(i)!).padStart(10, '0')} 00000 n \n`;
            }
            x += `trailer\n<< /Size 5 /Root 1 0 R /ID ${trailerId} >>\nstartxref\n${xStart}\n%%EOF\n`;
            add(enc(x));
            return Buffer.concat(p);
        };

        for (const [label, indirectElement] of [
            ['indirect-array', false],
            ['indirect-elem', true],
        ] as const) {
            const indPath = join(tempRoot, `id-${label}.pdf`);
            const croppedPath = join(tempRoot, `id-${label}-crop.pdf`);
            const rotatedPath = join(tempRoot, `id-${label}-rotate.pdf`);
            await writeFile(indPath, buildIndirectIdPdf(indirectElement));
            await runDesktopEngine(
                {
                    kind: 'pdf-operation',
                    options: {
                        operation: 'cropFile',
                        afterPage: 0,
                        pages: [1],
                        payload: { top: 10, bottom: 10, left: 10, right: 10 },
                    },
                },
                [indPath],
                { outputPath: croppedPath },
            );
            const [cId0, cId1] = await readTrailerIds(croppedPath);
            expect(cId0).toBe(indId0);
            expect(cId1).toMatch(/^[0-9a-f]{32}$/u);
            expect(cId1).not.toBe(indId1);

            await runDesktopEngine(
                {
                    kind: 'pdf-operation',
                    options: {
                        operation: 'saveMutations',
                        payload: {
                            modifiedAt: 'D:20261203000000Z',
                            mutations: { pageRotations: [{ pageIndex: 0, angle: 90 }] },
                        },
                    },
                },
                [indPath],
                { outputPath: rotatedPath },
            );
            const [rId0, rId1] = await readTrailerIds(rotatedPath);
            expect(rId0).toBe(indId0);
            expect(rId1).toMatch(/^[0-9a-f]{32}$/u);
            expect(rId1).not.toBe(indId1);
        }
    }, TIMEOUT_MS);

    it('runs appendAdmission, metadata page sizes sidecar, OCR text layer, appearance-source save, and sparse append cleanly', async () => {
        tempRoot = await mkdtemp(join(tmpdir(), 'evb-desktop-engine-typed-'));
        const inputPath = join(tempRoot, 'input.pdf');
        const ocrOutPath = join(tempRoot, 'ocr-output.pdf');
        await createMultiPagePdf(inputPath, 1);

        const admission = await runDesktopEngine(
            { kind: 'pdf-operation', options: { operation: 'appendAdmission', afterPage: 1 } },
            [inputPath],
        );
        expect(admission.report.data).toEqual({
            verdict: 'appendable',
            reason: null,
        });

        const sizesPath = join(tempRoot, 'sizes.jsonl');
        await runDesktopEngine(
            { kind: 'pdf-operation', options: { operation: 'readPageSizesSidecar', afterPage: 1 } },
            [inputPath],
            { outputPath: sizesPath },
        );
        expect(JSON.parse((await readFile(sizesPath, 'utf8')).split('\n')[0]!)).toMatchObject({
            pageCount: 1,
            dominantImageAnalysis: 'unavailable',
        });

        const layerPath = join(tempRoot, 'layer.json');
        await writeFile(
            layerPath,
            JSON.stringify({
                rasterWidthPx: 200,
                rasterHeightPx: 200,
                blocks: [
                    {
                        lines: [
                            {
                                bbox: [10, 10, 100, 30],
                                direction: 'ltr',
                                words: [{ text: 'PW09typed', bbox: [10, 10, 100, 30], direction: 'ltr', spaceAfter: false }],
                            },
                        ],
                    },
                ],
            }),
        );
        await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'ocrTextLayer',
                    afterPage: 1,
                    payload: { pages: [{ pageNumber: 1, source: 0 }] },
                },
            },
            [inputPath, layerPath],
            { outputPath: ocrOutPath },
        );
        const visibility = await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'ocrTextVisibility',
                    afterPage: 0,
                    pages: [1],
                    payload: 'with-evb-ocr-text',
                },
            },
            [ocrOutPath],
        );
        expect(visibility.report.data).toMatchObject({
            pages: [expect.objectContaining({ pageNumber: 1 })],
        });
        checkWithExternalQpdf(ocrOutPath);

        const original = await readFile(inputPath);
        const save = await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'saveMutationsReported',
                    afterPage: 1,
                    payload: {
                        modifiedAt: 'D:20261001000000Z',
                        mutations: { pageRotations: [{ pageIndex: requirePageIndex(0), angle: 90 }] },
                    },
                },
            },
            [inputPath, ocrOutPath],
            { outputPath: inputPath },
        );
        expect(save.report.appended).toBe(true);
        expect(save.report.data).toBeDefined();
        const appended = await readFile(inputPath);
        expect(appended.subarray(0, original.length)).toEqual(original);
        expect(appended.length).toBeGreaterThan(original.length);
        expect((await PDFDocument.load(appended)).getPage(0).getRotation().angle).toBe(90);

        // 32 MiB sparse staged append preserves the input file and writes a clean output without leftovers.
        const sparseDir = join(tempRoot, 'sparse');
        await mkdir(sparseDir);
        const sparseIn = join(sparseDir, 'input.pdf');
        const sparseOut = join(sparseDir, 'output.pdf');
        const sourceLength = await createSparsePdf(sparseIn, 32 * 1024 * 1024);
        const sparseSave = await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'saveMutationsReported',
                    afterPage: 0,
                    payload: {
                        modifiedAt: 'D:20261001000000Z',
                        mutations: { pageRotations: [{ pageIndex: requirePageIndex(0), angle: 90 }] },
                    },
                },
            },
            [sparseIn],
            { outputPath: sparseOut },
        );
        expect(sparseSave.report.appended).toBe(true);
        expect((await stat(sparseIn)).size).toBe(sourceLength);
        expect((await stat(sparseOut)).size).toBeGreaterThan(sourceLength);
        expect((await readdir(sparseDir)).sort()).toEqual(['input.pdf', 'output.pdf']);
    }, TIMEOUT_MS);
});
