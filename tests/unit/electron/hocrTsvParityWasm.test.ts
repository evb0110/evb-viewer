import {existsSync} from 'node:fs';
import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {createCanvas, GlobalFonts} from '@napi-rs/canvas';
import {beforeAll, describe, expect, it} from 'vitest';
import type {IOcrPassPlan} from '@contracts/browserOcrEngine';
import type {TOcrModelCode} from '@contracts/ocrLanguages';
import {readHocrPages, type IHocrPage} from '@ocr-core/hocrReading';
import {findHocrTsvMismatches, withHocrTsvParityCheck} from '@ocr-core/hocrTsvParity';
import {
    createTesseractEngine,
    type IOcrEngineRequest,
    type ITesseractEngine,
    type TTesseractModuleFactory,
} from '@ocr-core/tesseractEngine';
import {createTesseractPassPlan, type ITesseractOutputs} from '@ocr-core/tesseractRecipe';
import {readTesseractWords} from '@ocr-core/tesseractTsv';

// The shipped engine pair (scripts/build-tesseract-wasm.sh) and the pinned
// models. Runtime binary staging provides the models; a checkout without one
// skips the pages that need it.
const ENGINE_DIR = join(process.cwd(), 'public/wasm');
const TESSDATA = join(process.cwd(), 'resources/tesseract/tessdata');
const FONTS = join(process.cwd(), 'scripts/fixtures/ocr-language-fonts');

const FONT_FILES = {
    serif: 'NotoSerif-Regular.ttf',
    naskh: 'NotoNaskhArabic-Regular.ttf',
    hebrew: 'NotoSerifHebrew-Regular.ttf',
    syriac: 'NotoSansSyriac-Regular.ttf',
} as const;
type TFont = keyof typeof FONT_FILES;

/** A run of text in one font; a line's runs follow its paragraph's direction. */
type TRun = [text: string, font: TFont];

interface IParityPage {
    name: string;
    languages: TOcrModelCode[];
    rtl?: boolean;
    /** Degrees the text is turned on the page. */
    rotation?: number;
    lines: TRun[][];
}

const SIDEWAYS_PAGE = 'English turned on its side';
const SKEWED_PAGE = 'English skewed by three degrees';
const SKEW_DEGREES = 3;

const PAGES: IParityPage[] = [
    {
        name: 'English with markup characters',
        languages: ['eng'],
        lines: [[['The quick brown fox & <jumps> "over"', 'serif']], [["the lazy dog's 1234 times.", 'serif']]],
    },
    {
        name: 'pointed Arabic',
        languages: ['ara'],
        rtl: true,
        lines: [[['بِسْمِ اللَّهِ الرَّحْمَٰنِ الرَّحِيمِ', 'naskh']], [['الحمد لله رب العالمين ١٢٣', 'naskh']]],
    },
    {
        name: 'pointed Hebrew',
        languages: ['heb'],
        rtl: true,
        lines: [[['בְּרֵאשִׁית בָּרָא אֱלֹהִים', 'hebrew']], [['אֵת הַשָּׁמַיִם וְאֵת הָאָרֶץ', 'hebrew']]],
    },
    {
        name: 'polytonic Greek',
        languages: ['grc'],
        lines: [[['Ἐν ἀρχῇ ἦν ὁ λόγος,', 'serif']], [['καὶ ὁ λόγος ἦν πρὸς τὸν θεόν', 'serif']]],
    },
    {
        name: 'vocalized Syriac',
        languages: ['syr'],
        rtl: true,
        lines: [[['ܒܪܫܝܬ ܐܝܬܘܗܝ ܗܘܐ ܡܠܬܐ', 'syriac']], [['ܡܰܠܟܳܐ ܕܰܫܡܰܝܳܐ', 'syriac']]],
    },
    {
        name: 'Arabic with English runs',
        languages: ['ara', 'eng'],
        rtl: true,
        lines: [
            [
                ['النص العربي', 'naskh'],
                ['Hello World 2024', 'serif'],
                ['مرحبا', 'naskh'],
            ],
            [
                ['English text', 'serif'],
                ['مرحبا بكم', 'naskh'],
                ['here', 'serif'],
            ],
        ],
    },
    {
        name: 'Hebrew with English runs',
        languages: ['heb', 'eng'],
        rtl: true,
        lines: [
            [
                ['שלום', 'hebrew'],
                ['PDF Viewer', 'serif'],
                ['עולם', 'hebrew'],
            ],
            [
                ['This is', 'serif'],
                ['עברית', 'hebrew'],
                ['text', 'serif'],
            ],
        ],
    },
    {
        name: SIDEWAYS_PAGE,
        languages: ['eng'],
        rotation: 90,
        lines: [[['Rotated words on a page', 'serif']], [['second line of the text', 'serif']], [['third line reads along', 'serif']]],
    },
    {
        name: SKEWED_PAGE,
        languages: ['eng'],
        rotation: SKEW_DEGREES,
        lines: [[['A page scanned a little askew', 'serif']], [['keeps its baseline slope', 'serif']]],
    },
];

const hasEngine = ['evb-tesseract.mjs', 'evb-tesseract.wasm'].every((name) => existsSync(join(ENGINE_DIR, name)));
const hasModels = (languages: readonly TOcrModelCode[]) =>
    languages.every((language) => existsSync(join(TESSDATA, `${language}.traineddata`)));

const FONT_SIZE = 56;
const LINE_PITCH = 110;
const MARGIN = 80;
const RUN_GAP = 28;
/** Room above and below a skewed page's lines for the ends they tilt up or down. */
const SKEW_ROOM = 200;

/** The page as the grayscale PGM raster the engine reads. */
function renderPage(spec: IParityPage) {
    const sideways = Math.abs(spec.rotation ?? 0) === 90;
    const width = sideways ? 900 : 1700;
    const height = sideways ? 1500 : MARGIN * 2 + spec.lines.length * LINE_PITCH + (spec.rotation ? SKEW_ROOM : 0);
    // The text is laid out as on an upright page, then turned about the page's centre.
    const [layoutWidth, layoutHeight] = sideways ? [height, width] : [width, height];
    const canvas = createCanvas(width, height);
    const context = canvas.getContext('2d');
    context.fillStyle = '#fff';
    context.fillRect(0, 0, width, height);
    context.fillStyle = '#000';
    if (spec.rotation) {
        context.translate(width / 2, height / 2);
        context.rotate((spec.rotation * Math.PI) / 180);
        context.translate(-layoutWidth / 2, -layoutHeight / 2);
    }
    spec.lines.forEach((runs, index) => {
        const y = MARGIN + FONT_SIZE + index * LINE_PITCH + (sideways || !spec.rotation ? 0 : SKEW_ROOM / 2);
        let x = spec.rtl ? layoutWidth - MARGIN : MARGIN;
        for (const [text, font] of runs) {
            context.font = `${FONT_SIZE}px EvbParity-${font}`;
            context.direction = font === 'serif' ? 'ltr' : 'rtl';
            context.textAlign = spec.rtl ? 'right' : 'left';
            context.fillText(text, x, y);
            const advance = context.measureText(text).width + RUN_GAP;
            x += spec.rtl ? -advance : advance;
        }
    });
    const pixels = context.getImageData(0, 0, width, height).data;
    const header = new TextEncoder().encode(`P5\n${width} ${height}\n255\n`);
    const page = new Uint8Array(header.byteLength + width * height);
    page.set(header);
    for (let pixel = 0; pixel < width * height; pixel += 1) {
        page[header.byteLength + pixel] = pixels[pixel * 4]!;
    }
    return page;
}

function recognitionPass(languages: readonly TOcrModelCode[], outputs: ITesseractOutputs) {
    return createTesseractPassPlan({outputBase: '/work/out', languages, dpi: 300, outputs});
}

/** The production TSV pass also writing hOCR down to its words, as the parity check runs it. */
function withWordHocr(pass: IOcrPassPlan): IOcrPassPlan {
    return {...pass, runtime: {...pass.runtime, outputs: {...pass.runtime.outputs, hocr: true}}};
}

function pageWords(pages: readonly IHocrPage[]) {
    return pages.flatMap((page) =>
        page.blocks.flatMap((block) => block.paragraphs.flatMap((paragraph) => paragraph.lines.flatMap((line) => line.words))),
    );
}

describe.runIf(hasEngine)('hOCR and TSV of the shipped Tesseract WASM engine', () => {
    let recognize: ITesseractEngine;
    const read = new Map<string, IHocrPage[]>();
    /** TSV words that end in the bidi marks the hOCR reader drops. */
    const markedTsvWords: string[] = [];

    beforeAll(async () => {
        for (const [font, file] of Object.entries(FONT_FILES)) {
            expect(GlobalFonts.registerFromPath(join(FONTS, file), `EvbParity-${font}`)).toBeTruthy();
        }
        const [imported, module] = await Promise.all([
            import(pathToFileURL(join(ENGINE_DIR, 'evb-tesseract.mjs')).href) as Promise<{default: TTesseractModuleFactory}>,
            readFile(join(ENGINE_DIR, 'evb-tesseract.wasm')).then((bytes) => WebAssembly.compile(bytes)),
        ]);
        recognize = createTesseractEngine({
            loadEngine: async () => ({factory: imported.default, module}),
            loadModel: async (code) => new Uint8Array(await readFile(join(TESSDATA, `${code}.traineddata`))),
        });
    });

    for (const spec of PAGES) {
        it.runIf(hasModels(spec.languages))(`holds the same words on the ${spec.name} page`, {timeout: 120_000}, async () => {
            const result = await recognize({
                image: renderPage(spec),
                passes: [withWordHocr(recognitionPass(spec.languages, {tsv: true}))],
            });
            const [tsv, hocr] = result.passes[0]!.outputs.map((bytes) => new TextDecoder().decode(bytes));

            expect(hocr).not.toContain('ocrx_cinfo');
            expect(findHocrTsvMismatches(hocr!, tsv!)).toEqual([]);
            const pages = readHocrPages(hocr!);
            expect(pageWords(pages).length).toBeGreaterThan(0);
            expect(pageWords(pages).length).toBe(readTesseractWords(tsv!).length);
            read.set(spec.name, pages);
            markedTsvWords.push(...readTesseractWords(tsv!).flatMap((word) => (/[\u200E\u200F]$/u.test(word.text) ? [word.text] : [])));
        });
    }

    it.runIf(PAGES.every((spec) => hasModels(spec.languages)))(
        'covers right-to-left paragraphs, word overrides and Tesseract bidi marks',
        {timeout: 30_000},
        () => {
            expect([...read.keys()]).toEqual(PAGES.map((spec) => spec.name));
            const paragraphs = [...read.values()].flatMap((pages) =>
                pages.flatMap((page) => page.blocks.flatMap((block) => block.paragraphs)),
            );
            const words = [...read.values()].flatMap(pageWords);
            expect(paragraphs.some((paragraph) => paragraph.direction === 'rtl')).toBe(true);
            expect(paragraphs.some((paragraph) => paragraph.direction === 'ltr')).toBe(true);
            // Mixed pages: a Latin word in a right-to-left paragraph names its own language and direction.
            const overrides = paragraphs.flatMap((paragraph) =>
                paragraph.direction === 'rtl' ? paragraph.lines.flatMap((line) => line.words.map((word) => ({paragraph, word}))) : [],
            );
            expect(overrides.some(({word}) => word.direction === 'ltr')).toBe(true);
            expect(overrides.some(({paragraph, word}) => word.lang !== undefined && word.lang !== paragraph.lang)).toBe(true);
            // Pointed Hebrew, vowelled Arabic and Syriac come back with their combining marks.
            expect(words.some((word) => /\p{Mn}/u.test(word.text))).toBe(true);
            // Tesseract marks the end of a Latin run in a right-to-left line, in both outputs.
            expect(markedTsvWords.length).toBeGreaterThan(0);
            expect(words.every((word) => !/[\u200E\u200F]$/u.test(word.text))).toBe(true);
        },
    );

    /*
     * Tesseract writes `textangle` only for a block it reports as turned from
     * page-up, which takes orientation detection (PSM 0 or 1 with
     * osd.traineddata). The app accepts neither and ships no OSD model. Under
     * its modes the pinned -r3 engine reads a sideways page by turning the
     * text internally and reports its blocks page-up, so their lines carry
     * neither `textangle` nor `baseline`: checked over pages turned -90, 90
     * and 180 degrees and skewed 3 degrees at PSM 3, 4, 5 and 6, 279 lines and
     * not one `textangle`. hocrReading.test.ts covers reading `textangle`.
     */
    it.runIf(hasModels(['eng']))('reads a sideways page without a text angle and a skewed page by its baseline', {timeout: 30_000}, () => {
        const lineTexts = (name: string) =>
            read.get(name)!.flatMap((page) => page.blocks.flatMap((block) => block.paragraphs.flatMap((paragraph) => paragraph.lines)));
        const specText = (name: string) =>
            PAGES.find((spec) => spec.name === name)!.lines.map((runs) => runs.map(([text]) => text).join(' '));

        const sideways = lineTexts(SIDEWAYS_PAGE);
        expect(sideways.map((line) => line.words.map((word) => word.text).join(' '))).toEqual(specText(SIDEWAYS_PAGE));
        for (const line of sideways) {
            expect(line.textAngle).toBeUndefined();
            expect(line.baseline).toBeUndefined();
            // Turned a quarter, the line runs down the page.
            expect(line.box[3] - line.box[1]).toBeGreaterThan(line.box[2] - line.box[0]);
        }

        const skewed = lineTexts(SKEWED_PAGE);
        expect(skewed.map((line) => line.words.map((word) => word.text).join(' '))).toEqual(specText(SKEWED_PAGE));
        for (const line of skewed) {
            expect(line.textAngle).toBeUndefined();
            expect(line.baseline!.slope).toBeCloseTo(Math.tan((SKEW_DEGREES * Math.PI) / 180), 2);
        }
    });

    it.runIf(hasModels(['eng']))('checks the production recipe passes through the corpus wrapper', {timeout: 120_000}, async () => {
        const sent: IOcrPassPlan[][] = [];
        const checked = withHocrTsvParityCheck((request: IOcrEngineRequest) => {
            sent.push(request.passes);
            return recognize(request);
        });
        // The production pass and the early-print base pass, which writes hOCR with character boxes itself.
        const production = recognitionPass(['eng'], {tsv: true, pdf: true});
        const earlyPrintBase = {...recognitionPass(['eng'], {pdf: true, tsv: true, hocr: true}), outputBase: '/work/early'};
        const result = await checked({image: renderPage(PAGES[0]!), passes: [production, earlyPrintBase]});

        // The production pass wrote word hOCR on its own warm instance; the early-print pass ran as planned.
        expect(sent[0]).toEqual([withWordHocr(production), earlyPrintBase]);
        expect(sent[0]![0]!.initKey).toBe(production.initKey);
        const [pdf, tsv, hocr] = result.passes[1]!.outputs;
        expect(result.passes[0]!.outputs).toHaveLength(2);
        expect(new TextDecoder().decode(result.passes[0]!.outputs[1])).toContain('\tquick\n');
        expect(new TextDecoder().decode(pdf!.subarray(0, 5))).toBe('%PDF-');
        expect(new TextDecoder().decode(tsv)).toContain('\tquick\n');
        expect(new TextDecoder().decode(hocr)).toContain('ocrx_cinfo');
    });
});
