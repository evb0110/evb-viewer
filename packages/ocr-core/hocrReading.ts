/** One recognized character with the alternatives Tesseract weighed for it. */
export interface IHocrChar {
    text: string;
    confidence: number;
    left: number;
    right: number;
    /** Alternative characters and their confidence, 0 to 100. */
    choices: ReadonlyMap<string, number>;
}

export interface IHocrWord {
    chars: IHocrChar[];
}

export interface IHocrLine {
    box: readonly [number, number, number, number];
    /** Tesseract's estimate of the line's letter height, in pixels. */
    letterHeight: number;
    words: IHocrWord[];
}

const LINE_START = /<span class='ocr_(?:line|header|textfloat|caption)' id='[^']*' title="([^"]*)"/gu;
const CHAR =
    /<span class='ocrx_cinfo' title='x_bboxes (\d+) (\d+) (\d+) (\d+); x_conf ([\d.]+)'>([^<]*)<\/span>(\s*<span class='ocrx_cinfo' id='lstm_choices[^']*'>(?:\s*<span class='ocrx_cinfo' id='choice[^']*' title='x_confs [\d.]+'>[^<]*<\/span>)*\s*<\/span>)?/gu;
const CHOICE = /x_confs ([\d.]+)'>([^<]*)</gu;
const BOX = /bbox (\d+) (\d+) (\d+) (\d+)/u;
const LETTER_HEIGHT = /x_size ([\d.]+)/u;

const NAMED_ENTITIES: Readonly<Record<string, string>> = {
    amp: '&',
    lt: '<',
    gt: '>',
    quot: '"',
    apos: "'",
};

/**
 * Decodes the character references hOCR text can hold: the named ones
 * Tesseract's `HOcrEscape` writes and decimal or hexadecimal code points,
 * astral ones included. A reference that names no character stays as written.
 */
export function decodeHocrEntities(text: string) {
    return text.replace(/&(?:#(\d+)|#[xX]([\da-fA-F]+)|([a-zA-Z]+));/gu, (entity, decimal?: string, hex?: string, name?: string) => {
        if (name !== undefined) {
            return NAMED_ENTITIES[name] ?? entity;
        }
        const codePoint = decimal !== undefined ? Number.parseInt(decimal, 10) : Number.parseInt(hex!, 16);
        const isScalarValue = codePoint <= 0x10ffff && (codePoint < 0xd800 || codePoint > 0xdfff);
        return isScalarValue ? String.fromCodePoint(codePoint) : entity;
    });
}

function unescapeHocr(text: string) {
    return decodeHocrEntities(text).normalize('NFC');
}

/**
 * Reads the lines of Tesseract's hOCR written with `hocr_char_boxes` and,
 * optionally, `lstm_choice_mode=2`. Words come in Tesseract's order, the order
 * of the TSV's non-empty words.
 */
export function readHocrLines(hocr: string): IHocrLine[] {
    const starts = [...hocr.matchAll(LINE_START)];
    const lines: IHocrLine[] = [];
    starts.forEach((start, index) => {
        const title = start[1]!;
        const box = title.match(BOX);
        if (!box) {
            return;
        }
        const chunk = hocr.slice(start.index, starts[index + 1]?.index ?? hocr.length);
        const words: IHocrWord[] = [];
        for (const wordChunk of chunk.split("<span class='ocrx_word'").slice(1)) {
            const chars: IHocrChar[] = [];
            for (const match of wordChunk.matchAll(CHAR)) {
                const choices = new Map<string, number>();
                for (const choice of (match[7] ?? '').matchAll(CHOICE)) {
                    const text = unescapeHocr(choice[2]!);
                    choices.set(text, Math.max(choices.get(text) ?? 0, Number(choice[1])));
                }
                // A character Tesseract composed from several code points keeps one slot each.
                [...unescapeHocr(match[6]!)].forEach((text, part) =>
                    chars.push({
                        text,
                        confidence: Number(match[5]),
                        left: Number(match[1]),
                        right: Number(match[3]),
                        choices: part === 0 ? choices : new Map(),
                    }),
                );
            }
            if (chars.length > 0) {
                words.push({ chars });
            }
        }
        if (words.length === 0) {
            return;
        }
        lines.push({
            box: [Number(box[1]), Number(box[2]), Number(box[3]), Number(box[4])],
            letterHeight: Number(title.match(LETTER_HEIGHT)?.[1] ?? Number(box[4]) - Number(box[2])),
            words,
        });
    });
    return lines;
}

export function hocrWordText(word: IHocrWord) {
    return word.chars.map((char) => char.text).join('');
}

/**
 * Projects a word-level hOCR hierarchy (`readHocrPages`) into line/character
 * form for readers that align text without character boxes or LSTM choices
 * (such as the `fra` ligature pass in early-print reading).
 */
export function hocrPagesToLines(pages: readonly IHocrPage[]): IHocrLine[] {
    const lines: IHocrLine[] = [];
    for (const page of pages) {
        for (const block of page.blocks) {
            for (const paragraph of block.paragraphs) {
                for (const line of paragraph.lines) {
                    const words: IHocrWord[] = [];
                    for (const word of line.words) {
                        const chars: IHocrChar[] = [...word.text.normalize('NFC')].map((text) => ({
                            text,
                            confidence: word.confidence,
                            left: word.box[0],
                            right: word.box[2],
                            choices: new Map(),
                        }));
                        if (chars.length > 0) {
                            words.push({ chars });
                        }
                    }
                    if (words.length > 0) {
                        lines.push({
                            box: line.box,
                            letterHeight: line.letterHeight ?? line.box[3] - line.box[1],
                            words,
                        });
                    }
                }
            }
        }
    }
    return lines;
}

/** A box in page pixels as hOCR's `bbox` gives it: left, top, right, bottom. */
export type THocrBox = readonly [left: number, top: number, right: number, bottom: number];

export type THocrTextDirection = 'ltr' | 'rtl';

/** A line's baseline, `y = slope * x + intercept` from the bottom left corner of the line's box. */
export interface IHocrBaseline {
    slope: number;
    intercept: number;
}

/**
 * Tesseract writes a baseline for a line of an upright block and only the
 * block's rotation (`textangle`, 90, 180 or 270) otherwise, never both. A line
 * whose baseline Tesseract could not fit has neither.
 */
export type THocrLineGeometry =
    | { baseline: IHocrBaseline; textAngle?: undefined }
    | { baseline?: undefined; textAngle: number }
    | { baseline?: undefined; textAngle?: undefined };

/** A recognized word with its reading direction and language, its own or its paragraph's. */
export interface IHocrTextWord {
    text: string;
    box: THocrBox;
    /** `x_wconf`, 0 to 100, truncated as the TSV's confidence is when it is read. */
    confidence: number;
    direction: THocrTextDirection;
    lang?: string;
}

/** `ocr_line`, or the line class Tesseract gives a heading, pull-out or caption block. */
export type THocrLineKind = 'line' | 'header' | 'textfloat' | 'caption';

export type THocrTextLine = THocrLineGeometry & {
    kind: THocrLineKind;
    box: THocrBox;
    /** Tesseract's `x_size` estimate of the line's letter height, in pixels, when present. */
    letterHeight?: number;
    /** The paragraph's; Tesseract 5.5.3 writes `dir` and `lang` on paragraphs and words only. */
    direction: THocrTextDirection;
    lang?: string;
    words: IHocrTextWord[];
};

export interface IHocrParagraph {
    box: THocrBox;
    direction: THocrTextDirection;
    lang?: string;
    lines: THocrTextLine[];
}

/** `ocr_carea`, Tesseract's text block. */
export interface IHocrTextBlock {
    box: THocrBox;
    paragraphs: IHocrParagraph[];
}

export interface IHocrPage {
    /** Tesseract writes the page's `bbox` as `0 0 width height`. */
    box: THocrBox;
    width: number;
    height: number;
    blocks: IHocrTextBlock[];
}

const TRAILING_BIDI_MARKS = /[\u200E\u200F]+$/u;

/**
 * Removes the left-to-right and right-to-left marks Tesseract appends to the
 * last character of a word that ends a run against the paragraph's direction.
 * Its hOCR and TSV both spell a word from the same characters, marks included.
 */
export function stripTrailingBidiMarks(text: string) {
    return text.replace(TRAILING_BIDI_MARKS, '');
}

type THocrToken = { kind: 'text'; text: string } | { kind: 'open' | 'close'; tag: string; source: string };

const TAG_NAME_START = /[a-zA-Z]/u;
const TAG_NAME_PART = /[\w:.-]/u;
const ATTRIBUTE_SPACE = /[\s/]/u;
const ATTRIBUTE_NAME_END = /[\s=/]/u;
const SPACE = /\s/u;

/**
 * Splits hOCR into text and tags in one pass, each character read once: a
 * quoted attribute value may hold `>`. Comments, declarations, processing
 * instructions and a `<` that starts no tag are skipped. Like an HTML parser at
 * the end of the file, a comment or tag left open there ends the document.
 */
function* readHocrTokens(hocr: string): Generator<THocrToken> {
    let cursor = 0;
    while (cursor < hocr.length) {
        if (hocr[cursor] !== '<') {
            const next = hocr.indexOf('<', cursor);
            const end = next < 0 ? hocr.length : next;
            yield { kind: 'text', text: hocr.slice(cursor, end) };
            cursor = end;
            continue;
        }
        if (hocr.startsWith('<!--', cursor)) {
            const end = hocr.indexOf('-->', cursor + 4);
            cursor = end < 0 ? hocr.length : end + 3;
            continue;
        }
        if (hocr[cursor + 1] === '!' || hocr[cursor + 1] === '?') {
            const end = hocr.indexOf('>', cursor + 2);
            cursor = end < 0 ? hocr.length : end + 1;
            continue;
        }
        const closes = hocr[cursor + 1] === '/';
        const nameStart = cursor + (closes ? 2 : 1);
        if (!TAG_NAME_START.test(hocr[nameStart] ?? '')) {
            cursor += 1;
            continue;
        }
        let nameEnd = nameStart + 1;
        while (nameEnd < hocr.length && TAG_NAME_PART.test(hocr[nameEnd]!)) {
            nameEnd += 1;
        }
        let end = nameEnd;
        let quote: string | null = null;
        for (; end < hocr.length; end += 1) {
            const char = hocr[end];
            if (quote) {
                quote = char === quote ? null : quote;
            } else if (char === '"' || char === "'") {
                quote = char;
            } else if (char === '>') {
                break;
            }
        }
        if (end >= hocr.length) {
            return;
        }
        yield { kind: closes ? 'close' : 'open', tag: hocr.slice(nameStart, nameEnd).toLowerCase(), source: hocr.slice(nameEnd, end) };
        cursor = end + 1;
    }
}

const LINE_KINDS: Readonly<Record<string, THocrLineKind>> = {
    ocr_line: 'line',
    ocr_header: 'header',
    ocr_textfloat: 'textfloat',
    ocr_caption: 'caption',
};

/** Hierarchy levels, outermost first. */
const PAGE = 0;
const BLOCK = 1;
const PARAGRAPH = 2;
const LINE = 3;
const WORD = 4;
type THocrLevel = typeof PAGE | typeof BLOCK | typeof PARAGRAPH | typeof LINE | typeof WORD;

interface IOpenElement {
    tag: string;
    level?: THocrLevel;
    builder?: object;
    /** Inside the LSTM alternatives of a character: none of it is the word's text. */
    ignoresText: boolean;
}

interface IBuilderBox {
    box: THocrBox | null;
}

interface IPageBuilder extends IBuilderBox {
    blocks: IHocrTextBlock[];
}
interface IBlockBuilder extends IBuilderBox {
    paragraphs: IHocrParagraph[];
}
interface IParagraphBuilder extends IBuilderBox {
    direction: THocrTextDirection;
    lang?: string;
    lines: THocrTextLine[];
}
interface ILineBuilder extends IBuilderBox {
    kind: THocrLineKind;
    geometry: THocrLineGeometry;
    letterHeight?: number;
    direction?: THocrTextDirection;
    words: IHocrTextWord[];
}
interface IWordBuilder extends IBuilderBox {
    confidence: number;
    direction?: THocrTextDirection;
    lang?: string;
    text: string[];
}

/** A tag's quoted `name="value"` attributes, read in one pass; unquoted values are ignored. */
function readAttributes(source: string) {
    const attributes = new Map<string, string>();
    let cursor = 0;
    const skipSpace = () => {
        while (cursor < source.length && SPACE.test(source[cursor]!)) {
            cursor += 1;
        }
    };
    while (cursor < source.length) {
        if (ATTRIBUTE_SPACE.test(source[cursor]!)) {
            cursor += 1;
            continue;
        }
        const nameStart = cursor;
        while (cursor < source.length && !ATTRIBUTE_NAME_END.test(source[cursor]!)) {
            cursor += 1;
        }
        const name = source.slice(nameStart, cursor);
        skipSpace();
        if (source[cursor] !== '=') {
            continue;
        }
        cursor += 1;
        skipSpace();
        const quote = source[cursor];
        if (quote !== '"' && quote !== "'") {
            continue;
        }
        const valueEnd = source.indexOf(quote, cursor + 1);
        if (valueEnd < 0) {
            break;
        }
        if (name) {
            attributes.set(name.toLowerCase(), decodeHocrEntities(source.slice(cursor + 1, valueEnd)));
        }
        cursor = valueEnd + 1;
    }
    return attributes;
}

/** The `title` properties, `name value value...` separated by semicolons. */
function readTitle(title: string | undefined) {
    const properties = new Map<string, number[]>();
    for (const property of (title ?? '').split(';')) {
        const [name, ...values] = property.trim().split(/\s+/u);
        if (name) {
            // `-0` from Tesseract's rounding reads as 0.
            properties.set(
                name,
                values.map((value) => Number(value) + 0),
            );
        }
    }
    return properties;
}

function readNumbers(properties: Map<string, number[]>, name: string, count: number) {
    const values = properties.get(name);
    return values && values.length >= count && values.slice(0, count).every(Number.isFinite) ? values.slice(0, count) : null;
}

function readBox(properties: Map<string, number[]>): THocrBox | null {
    const box = readNumbers(properties, 'bbox', 4);
    return box ? [box[0]!, box[1]!, box[2]!, box[3]!] : null;
}

function readLineGeometry(properties: Map<string, number[]>): THocrLineGeometry {
    const textAngle = readNumbers(properties, 'textangle', 1);
    if (textAngle) {
        return { textAngle: textAngle[0]! };
    }
    const baseline = readNumbers(properties, 'baseline', 2);
    return baseline ? { baseline: { slope: baseline[0]!, intercept: baseline[1]! } } : {};
}

function readDirection(value: string | undefined): THocrTextDirection | undefined {
    const direction = value?.trim().toLowerCase();
    return direction === 'rtl' || direction === 'ltr' ? direction : undefined;
}

function readLang(value: string | undefined) {
    const lang = value?.trim();
    return lang ? lang : undefined;
}

/** The smallest box around `boxes`, however many there are. */
function unionBox(boxes: readonly THocrBox[]): THocrBox | null {
    if (boxes.length === 0) {
        return null;
    }
    let [left, top, right, bottom] = boxes[0]!;
    for (const box of boxes) {
        left = Math.min(left, box[0]);
        top = Math.min(top, box[1]);
        right = Math.max(right, box[2]);
        bottom = Math.max(bottom, box[3]);
    }
    return [left, top, right, bottom];
}

/**
 * Reads Tesseract's hOCR into its page, block, paragraph, line and word
 * hierarchy, written with or without `hocr_char_boxes`. Words are the TSV's
 * non-empty words in the TSV's order and boxes; their text is decoded, unwrapped
 * from `<strong>` and `<em>`, and loses Tesseract's trailing bidi marks, but is
 * not normalized, so combining marks keep the order Tesseract wrote. A word,
 * line, paragraph or block outside its parent gets one; containers without
 * words are left out.
 */
export function readHocrPages(hocr: string): IHocrPage[] {
    const pages: IHocrPage[] = [];
    const open: [IPageBuilder | null, IBlockBuilder | null, IParagraphBuilder | null, ILineBuilder | null, IWordBuilder | null] = [
        null,
        null,
        null,
        null,
        null,
    ];
    const stack: IOpenElement[] = [];

    const closeFrom = (level: THocrLevel) => {
        for (let current = WORD; current >= level; current -= 1) {
            closeLevel(current as THocrLevel);
        }
    };

    const closeLevel = (level: THocrLevel) => {
        const page = open[PAGE];
        const block = open[BLOCK];
        const paragraph = open[PARAGRAPH];
        const line = open[LINE];
        const word = open[WORD];
        if (level === WORD && word) {
            const text = stripTrailingBidiMarks(word.text.join('').trim());
            const lang = word.lang ?? paragraph!.lang;
            if (word.box && text.trim()) {
                line!.words.push({
                    text,
                    box: word.box,
                    confidence: word.confidence,
                    direction: word.direction ?? line!.direction ?? paragraph!.direction,
                    ...(lang === undefined ? {} : { lang }),
                });
            }
        } else if (level === LINE && line) {
            const box = line.box ?? unionBox(line.words.map((entry) => entry.box));
            if (box && line.words.length > 0) {
                paragraph!.lines.push({
                    kind: line.kind,
                    box,
                    ...(line.letterHeight === undefined ? {} : { letterHeight: line.letterHeight }),
                    ...line.geometry,
                    direction: line.direction ?? paragraph!.direction,
                    ...(paragraph!.lang === undefined ? {} : { lang: paragraph!.lang }),
                    words: line.words,
                });
            }
        } else if (level === PARAGRAPH && paragraph) {
            const box = paragraph.box ?? unionBox(paragraph.lines.map((entry) => entry.box));
            if (box && paragraph.lines.length > 0) {
                block!.paragraphs.push({
                    box,
                    direction: paragraph.direction,
                    ...(paragraph.lang === undefined ? {} : { lang: paragraph.lang }),
                    lines: paragraph.lines,
                });
            }
        } else if (level === BLOCK && block) {
            const box = block.box ?? unionBox(block.paragraphs.map((entry) => entry.box));
            if (box && block.paragraphs.length > 0) {
                page!.blocks.push({ box, paragraphs: block.paragraphs });
            }
        } else if (level === PAGE && page) {
            const box = page.box ?? unionBox(page.blocks.map((entry) => entry.box));
            if (box && (page.box || page.blocks.length > 0)) {
                pages.push({ box, width: box[2] - box[0], height: box[3] - box[1], blocks: page.blocks });
            }
        }
        open[level] = null;
    };

    // Opens what a level needs above it, for hOCR that leaves a parent out.
    const ensureParents = (level: THocrLevel) => {
        if (level > PAGE && !open[PAGE]) {
            open[PAGE] = { box: null, blocks: [] };
        }
        if (level > BLOCK && !open[BLOCK]) {
            open[BLOCK] = { box: null, paragraphs: [] };
        }
        if (level > PARAGRAPH && !open[PARAGRAPH]) {
            open[PARAGRAPH] = { box: null, direction: 'ltr', lines: [] };
        }
        if (level > LINE && !open[LINE]) {
            open[LINE] = { box: null, kind: 'line', geometry: {}, words: [] };
        }
    };

    const openLevel = (level: THocrLevel, attributes: Map<string, string>, lineKind: THocrLineKind) => {
        closeFrom(level);
        ensureParents(level);
        const title = readTitle(attributes.get('title'));
        const box = readBox(title);
        const direction = readDirection(attributes.get('dir'));
        const lang = readLang(attributes.get('lang'));
        if (level === PAGE) {
            open[PAGE] = { box, blocks: [] };
        } else if (level === BLOCK) {
            open[BLOCK] = { box, paragraphs: [] };
        } else if (level === PARAGRAPH) {
            open[PARAGRAPH] = { box, direction: direction ?? 'ltr', ...(lang === undefined ? {} : { lang }), lines: [] };
        } else if (level === LINE) {
            const letterHeight = readNumbers(title, 'x_size', 1)?.[0];
            open[LINE] = {
                box,
                kind: lineKind,
                geometry: readLineGeometry(title),
                ...(letterHeight === undefined ? {} : { letterHeight }),
                ...(direction ? { direction } : {}),
                words: [],
            };
        } else {
            open[WORD] = {
                box,
                confidence: readNumbers(title, 'x_wconf', 1)?.[0] ?? 0,
                ...(direction ? { direction } : {}),
                ...(lang === undefined ? {} : { lang }),
                text: [],
            };
        }
        return open[level]!;
    };

    for (const token of readHocrTokens(hocr)) {
        if (token.kind === 'text') {
            if (open[WORD] && !stack.at(-1)?.ignoresText && token.text.trim()) {
                open[WORD].text.push(decodeHocrEntities(token.text));
            }
            continue;
        }
        const { tag, source } = token;
        if (token.kind === 'close') {
            const index = stack.findLastIndex((element) => element.tag === tag);
            if (index < 0) {
                continue;
            }
            for (const element of stack.splice(index).reverse()) {
                if (element.level !== undefined && open[element.level] === element.builder) {
                    closeFrom(element.level);
                }
            }
            continue;
        }
        const selfClosing = source.trimEnd().endsWith('/');
        const attributes = readAttributes(source);
        const classes = (attributes.get('class') ?? '').split(/\s+/u);
        const lineKind = classes.map((name) => LINE_KINDS[name]).find((kind) => kind !== undefined);
        let level: THocrLevel | undefined;
        if (classes.includes('ocr_page')) {
            level = PAGE;
        } else if (classes.includes('ocr_carea')) {
            level = BLOCK;
        } else if (classes.includes('ocr_par')) {
            level = PARAGRAPH;
        } else if (lineKind) {
            level = LINE;
        } else if (classes.includes('ocrx_word')) {
            level = WORD;
        }
        const parentIgnoresText = stack.at(-1)?.ignoresText ?? false;
        // A character's alternatives (`lstm_choice_mode`) carry an id; the character itself does not.
        const ignoresText = parentIgnoresText || classes.includes('ocr_symbol') || (classes.includes('ocrx_cinfo') && attributes.has('id'));
        if (level === undefined) {
            if (!selfClosing) {
                stack.push({ tag, ignoresText });
            }
            continue;
        }
        const builder = openLevel(level, attributes, lineKind ?? 'line');
        if (selfClosing) {
            closeFrom(level);
            continue;
        }
        stack.push({ tag, ignoresText, level, builder });
    }
    closeFrom(PAGE);
    return pages;
}
