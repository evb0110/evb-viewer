import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import type { PDFRef } from 'pdf-lib';
import { PDFDocument, PDFName } from 'pdf-lib';

/*
 * Compact MRC scan pages as producers write them: a 150-DPI JPX paper
 * background under a 300-DPI JPX ink foreground whose direct `/SMask` is a
 * JBIG2 generic-region selection. The streams are real encoder output
 * (`tests/fixtures/scan-cleanup-mrc/generate.py`), so the page-ops engine's
 * I1/I2/I3 validation and the cleanup engine's decoders see genuine data.
 */

const FIXTURE_DIRECTORY = join(process.cwd(), 'tests/fixtures/scan-cleanup-mrc');

function fixture(name: string) {
    return new Uint8Array(readFileSync(join(FIXTURE_DIRECTORY, name)));
}

export const SCAN_CLEANUP_MRC_FIXTURE = {
    background: fixture('bg.jp2'),
    foreground: fixture('fg.jp2'),
    thickMask: fixture('mask-thick.jb2'),
    thinMask: fixture('mask-thin.jb2'),
    globals: fixture('globals.jb2g'),
    maskWithGlobals: fixture('mask-with-globals.jb2'),
    pagePoints: 72,
    foregroundPx: 300,
    backgroundPx: 150,
} as const;

type TScanCleanupMrcFixtureMask = 'thick' | 'thin' | 'globals';

export interface IScanCleanupMrcFixturePage {
    mask?: TScanCleanupMrcFixtureMask;
    /** The source's polarity for its selection: `/Decode [1 0]` when inverted. */
    maskDecode?: 'default' | 'inverted';
    /** Draws the layers inset from the page edge, so their placement is not page-aligned. */
    inset?: boolean;
}

interface IScanCleanupMrcFixtureObjects {
    background: PDFRef;
    foreground: PDFRef;
    mask: PDFRef;
}

/** Builds a compact MRC PDF, one page per entry, and the objects each page paints. */
export async function createScanCleanupMrcPdf(pages: readonly IScanCleanupMrcFixturePage[]) {
    const { pagePoints, foregroundPx, backgroundPx } = SCAN_CLEANUP_MRC_FIXTURE;
    const document = await PDFDocument.create();
    const globals = document.context.register(document.context.stream(SCAN_CLEANUP_MRC_FIXTURE.globals));
    const objects: IScanCleanupMrcFixtureObjects[] = [];
    for (const spec of pages) {
        const maskKind = spec.mask ?? 'thick';
        const page = document.addPage([pagePoints, pagePoints]);
        const background = document.context.register(
            document.context.stream(SCAN_CLEANUP_MRC_FIXTURE.background, {
                Type: 'XObject',
                Subtype: 'Image',
                Width: backgroundPx,
                Height: backgroundPx,
                ColorSpace: 'DeviceRGB',
                BitsPerComponent: 8,
                Filter: 'JPXDecode',
            }),
        );
        const mask = document.context.register(
            document.context.stream(
                maskKind === 'thick'
                    ? SCAN_CLEANUP_MRC_FIXTURE.thickMask
                    : maskKind === 'thin'
                      ? SCAN_CLEANUP_MRC_FIXTURE.thinMask
                      : SCAN_CLEANUP_MRC_FIXTURE.maskWithGlobals,
                {
                    Type: 'XObject',
                    Subtype: 'Image',
                    Width: foregroundPx,
                    Height: foregroundPx,
                    ColorSpace: 'DeviceGray',
                    BitsPerComponent: 1,
                    Filter: 'JBIG2Decode',
                    ...(spec.maskDecode === 'inverted' ? { Decode: [1, 0] } : {}),
                    ...(maskKind === 'globals' ? { DecodeParms: { JBIG2Globals: globals } } : {}),
                },
            ),
        );
        const foreground = document.context.register(
            document.context.stream(SCAN_CLEANUP_MRC_FIXTURE.foreground, {
                Type: 'XObject',
                Subtype: 'Image',
                Width: foregroundPx,
                Height: foregroundPx,
                ColorSpace: 'DeviceRGB',
                BitsPerComponent: 8,
                Filter: 'JPXDecode',
                SMask: mask,
            }),
        );
        const backgroundName = page.node.newXObject('Bg', background);
        const foregroundName = page.node.newXObject('Fg', foreground);
        const size = spec.inset ? pagePoints - 8 : pagePoints;
        const offset = spec.inset ? 4 : 0;
        const placed = (name: PDFName) =>
            `q ${String(size)} 0 0 ${String(size)} ${String(offset)} ${String(offset)} cm ${name.asString()} Do Q`;
        const content = document.context.register(document.context.flateStream(`${placed(backgroundName)}\n${placed(foregroundName)}\n`));
        page.node.set(PDFName.of('Contents'), content);
        objects.push({ background, foreground, mask });
    }
    return {
        bytes: new Uint8Array(await document.save({ useObjectStreams: false })),
        objects,
    };
}
