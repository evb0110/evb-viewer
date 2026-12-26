// Writes the scan cleanup witness PDFs the Electron e2e tests build, for the desktop port's process
// tests (`scan::process_tests`, appendix D E143, E144, E147, E148 and E149):
//   node desktop/scripts/make-scan-witnesses.mjs DIR
// Run from a checkout with node_modules installed. The facing book is `createScanCleanupFacingFixture`
// itself; the spread export and the one-pixel-per-point scan repeat the builders inside
// `scanCleanupBornDigitalSpreads.e2e.test.ts` and `scanCleanupLowDpiLargePage.e2e.test.ts`.
import { registerHooks } from 'node:module';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = new URL('../../', import.meta.url);
registerHooks({
    resolve(specifier, context, nextResolve) {
        const match = /^@(scripts|tests|contracts)\/([\w/.-]+?)(\.ts|\.mjs)?$/.exec(specifier);
        if (match) {
            const base = match[1] === 'contracts' ? 'packages/contracts' : match[1];
            const file = match[3] ? `${match[2]}${match[3]}` : `${match[2]}.ts`;
            return nextResolve(new URL(`${base}/${file}`, root).href, context);
        }
        return nextResolve(specifier, context);
    },
});

const out = process.argv[2];
if (!out) {
    throw new Error('usage: make-scan-witnesses.mjs DIR');
}
process.chdir(fileURLToPath(root));
const { PDFDict, PDFDocument, PDFName, PDFNumber, StandardFonts } = await import('pdf-lib');
const { createCanvas } = await import('@napi-rs/canvas');
const { FIXTURE_SERIF_FONT_FAMILY } = await import('../../tests/helpers/fixtureFonts.ts');
const { createScanCleanupFacingFixture } = await import('../../tests/helpers/createScanCleanupFacingFixture.ts');

// scanCleanupBornDigitalSpreads.e2e.test.ts
const PAGE_WIDTH = 464.882;
const PAGE_HEIGHT = 680.315;
const WORDS = 'the commission prepared a critical edition of the slavonic bible from every surviving manuscript tradition'.split(' ');

function drawPageBody(page, font, left, marker) {
    page.drawText(marker, { x: left, y: 600, size: 11, font });
    for (let line = 0; line < 34; line += 1) {
        const words = WORDS.slice(line % 5)
            .concat(WORDS)
            .slice(0, 9)
            .join(' ');
        page.drawText(words, { x: left, y: 575 - line * 14, size: 10, font });
    }
}

async function bornDigitalSpreads(fontWidths) {
    const doc = await PDFDocument.create();
    const font = await doc.embedFont(StandardFonts.TimesRoman);
    drawPageBody(doc.addPage([PAGE_WIDTH, PAGE_HEIGHT]), font, 70, 'TITLE PAGE');
    const spread = doc.addPage([PAGE_WIDTH * 2, PAGE_HEIGHT]);
    drawPageBody(spread, font, 70, 'VERSO TWO');
    drawPageBody(spread, font, PAGE_WIDTH + 55, 'RECTO TWO');
    drawPageBody(doc.addPage([PAGE_WIDTH * 2, PAGE_HEIGHT]), font, PAGE_WIDTH + 55, 'RECTO THREE');
    await font.embed();
    const fontDictionary = doc.context.lookup(font.ref, PDFDict);
    if (fontWidths) {
        const codes = Array.from({ length: 95 }, (_, index) => 32 + index);
        fontDictionary.set(PDFName.of('FirstChar'), PDFNumber.of(32));
        fontDictionary.set(PDFName.of('LastChar'), PDFNumber.of(126));
        fontDictionary.set(
            PDFName.of('Widths'),
            doc.context.obj(codes.map((code) => Math.round(font.widthOfTextAtSize(String.fromCharCode(code), 1000)))),
        );
    } else {
        fontDictionary.set(PDFName.of('BaseFont'), PDFName.of('CustomUnmeasured'));
    }
    return doc.save();
}

// scanCleanupLowDpiLargePage.e2e.test.ts
const SCAN_WIDTH = 2912;
const SCAN_HEIGHT = 4368;

async function onePixelPerPoint() {
    const canvas = createCanvas(SCAN_WIDTH, SCAN_HEIGHT);
    const context = canvas.getContext('2d');
    const paper = context.createLinearGradient(0, 0, SCAN_WIDTH, SCAN_HEIGHT);
    paper.addColorStop(0, '#f4ecd8');
    paper.addColorStop(1, '#e6d8bb');
    context.fillStyle = paper;
    context.fillRect(0, 0, SCAN_WIDTH, SCAN_HEIGHT);
    context.fillStyle = '#2b2620';
    context.font = `64px ${FIXTURE_SERIF_FONT_FAMILY}`;
    for (let line = 0; line < 40; line += 1) {
        context.fillText(`A page scanned at one pixel per point, line ${String(line + 1)}`, 260, 420 + line * 88);
    }
    const doc = await PDFDocument.create();
    const image = await doc.embedJpg(canvas.toBuffer('image/jpeg', 80));
    doc.addPage([SCAN_WIDTH, SCAN_HEIGHT]).drawImage(image, { x: 0, y: 0, width: SCAN_WIDTH, height: SCAN_HEIGHT });
    return doc.save();
}

writeFileSync(join(out, 'born-digital-spreads.pdf'), await bornDigitalSpreads(true));
writeFileSync(join(out, 'born-digital-unmeasured.pdf'), await bornDigitalSpreads(false));
writeFileSync(join(out, 'facing-book.pdf'), await createScanCleanupFacingFixture());
writeFileSync(join(out, 'one-pixel-per-point.pdf'), await onePixelPerPoint());
process.stdout.write('written\n');
