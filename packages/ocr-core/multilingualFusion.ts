import { uniq } from 'es-toolkit/array';
import {
    findOcrLanguage,
    withOcrModelSublanguages,
    type TOcrLanguageCode,
    type TOcrLanguageDirection,
    type TOcrLanguageScript,
    type TOcrModelCode,
} from '@contracts/ocrLanguages';
import { canReadEarlyPrint } from '@ocr-core/earlyPrintReading';
import type { IHocrPage, IHocrParagraph, IHocrTextBlock, IHocrTextWord, THocrBox, THocrTextLine } from '@ocr-core/hocrReading';
import { resolveTesseractLanguageConfig } from '@ocr-core/resolveTesseractLanguageConfig';

/**
 * Multi-language OCR reads a page once per selected script and fuses the
 * readings into one page, as ADR 0012 decides: the first selected language is
 * Primary and owns the layout, every script's text comes from the pass that
 * reads that script.
 */

/**
 * Revision of the multi-script pass planning and Stage 1 fusion algorithm.
 * Bump whenever pass partitioning, line placement, span decision, or reading
 * order semantics change so checkpointed pages from older recipes are not reused.
 */
export const MULTILINGUAL_FUSION_RECIPE_REVISION = 5;

/** One Tesseract pass of a multi-language selection: the selected languages written in one script. */
export interface IMultilingualScriptPass {
    script: TOcrLanguageScript;
    /** The `-l` languages, in selection order, without a language an earlier one's model already loads. */
    languages: TOcrLanguageCode[];
    /** The model files the pass mounts: its languages and the sub-languages their configs load. */
    models: TOcrModelCode[];
}

export interface IMultilingualPassPlan {
    primaryLanguage: TOcrLanguageCode;
    primaryDirection: TOcrLanguageDirection;
    /** Primary's script first, then the other scripts in the order they were first selected. */
    passes: IMultilingualScriptPass[];
}

/**
 * Plans one pass per script of the selection. A script with one selected
 * language reads it alone, with that language's own recipe; several languages
 * of one script read together as `-l a+b`, in selection order. A language
 * whose model closure an earlier language of its script already mounts adds
 * nothing and is left out: `ell` loads `grc`, so `ell+grc` reads as `ell`.
 */
export function planMultilingualScriptPasses(selectedLanguages: readonly TOcrLanguageCode[]): IMultilingualPassPlan {
    const selection = uniq(selectedLanguages);
    const primaryLanguage = selection[0];
    if (primaryLanguage === undefined) {
        throw new Error('Choose an OCR language to recognize');
    }
    const groups = new Map<TOcrLanguageScript, TOcrLanguageCode[]>();
    for (const code of selection) {
        const script = requireOcrLanguage(code).script;
        groups.set(script, [...(groups.get(script) ?? []), code]);
    }
    const passes = [...groups].map(([script, codes]): IMultilingualScriptPass => {
        const languages: TOcrLanguageCode[] = [];
        const mounted = new Set<TOcrModelCode>();
        for (const code of codes) {
            const closure = withOcrModelSublanguages([code]);
            if (closure.every((model) => mounted.has(model))) {
                continue;
            }
            languages.push(code);
            closure.forEach((model) => mounted.add(model));
        }
        return { script, languages, models: withOcrModelSublanguages(languages) };
    });
    return { primaryLanguage, primaryDirection: requireOcrLanguage(primaryLanguage).direction, passes };
}

/**
 * Canonical key for a page's planned script passes in Primary-first order.
 * Two selections share a key iff they run the exact same Tesseract passes in
 * the exact same order (for example `['ell', 'grc']` and `['ell']`, whereas
 * `['eng', 'heb']` and `['heb', 'eng']` differ because Primary owns layout).
 */
export function getMultilingualPassPlanKey(plan: IMultilingualPassPlan) {
    return plan.passes.map((pass) => resolveTesseractLanguageConfig(pass.languages).orderedLanguages.join('+')).join('|');
}

/**
 * Early-print rereads (`ita_old`, `fra`) replace words with Latin-script
 * readings, so a selection reads early print only when every language in it
 * is written in Latin script.
 */
export function canReadEarlyPrintForSelection(selectedLanguages: readonly TOcrLanguageCode[]) {
    return canReadEarlyPrint(selectedLanguages);
}

function requireOcrLanguage(code: string) {
    const language = findOcrLanguage(code);
    if (!language) {
        throw new Error(`Unsupported OCR language: ${code}`);
    }
    return language;
}

/** Whether a word, spelled as read, is in a pass's dictionary. */
export interface IMultilingualLexicon {
    has(word: string): boolean;
}

/**
 * A pass's dictionary from its models' dictionaries: their union, or none when
 * a model has none (null), so fusion never weighs one script's dictionary
 * against a script without one.
 */
export function combinePassLexicons(lexicons: readonly (IMultilingualLexicon | null)[]): IMultilingualLexicon | undefined {
    const present = lexicons.filter((lexicon) => lexicon !== null);
    if (present.length === 0 || present.length < lexicons.length) {
        return undefined;
    }
    return present.length === 1 ? present[0] : { has: (word) => present.some((lexicon) => lexicon.has(word)) };
}

/** One pass's reading of the pages, as `readHocrPages` gives it. */
export interface IMultilingualHocrPass extends Pick<IMultilingualScriptPass, 'script' | 'languages'> {
    pages: readonly IHocrPage[];
    /** The dictionary of every model the pass reads, when each has one: a tie-breaker between lookalike readings. */
    lexicon?: IMultilingualLexicon;
}

/**
 * The registry's scripts as Unicode script properties. Only a letter is
 * evidence of its script: digits (Arabic-Indic ones too), punctuation such as
 * the Hebrew geresh, and combining marks belong to no script's pass.
 */
const SCRIPT_LETTERS: ReadonlyArray<readonly [TOcrLanguageScript, RegExp]> = [
    ['latin', /\p{Script=Latin}/u],
    ['cyrillic', /\p{Script=Cyrillic}/u],
    ['greek', /\p{Script=Greek}/u],
    ['georgian', /\p{Script=Georgian}/u],
    ['arabic', /\p{Script=Arabic}/u],
    ['hebrew', /\p{Script=Hebrew}/u],
    ['syriac', /\p{Script=Syriac}/u],
];

const LETTER = /\p{L}/u;

/** Combining marks and format characters take no width of their own. */
const ZERO_WIDTH = /[\p{Mn}\p{Me}\p{Cf}]/u;

function readCharScript(char: string) {
    return LETTER.test(char) ? SCRIPT_LETTERS.find(([, pattern]) => pattern.test(char))?.[0] : undefined;
}

function countLetters(text: string) {
    let count = 0;
    for (const char of text) {
        count += LETTER.test(char) ? 1 : 0;
    }
    return count;
}

/** The characters that take width: a letter's combining marks add none. */
function countSpacing(text: string) {
    let count = 0;
    for (const char of text) {
        count += ZERO_WIDTH.test(char) ? 0 : 1;
    }
    return count;
}

/**
 * A line's writing direction in page pixels, as a unit vector: along x for an
 * upright line, tilted by its baseline's slope, or turned by its block's
 * `textangle`.
 */
interface IAxis {
    x: number;
    y: number;
}

/** A box measured along a line's axis (`start` to `end`) and across it (`near` to `far`, the next line's side). */
interface IExtent {
    start: number;
    end: number;
    near: number;
    far: number;
}

const UPRIGHT: IAxis = { x: 1, y: 0 };

function readLineAxis(line: THocrTextLine): IAxis {
    if (line.textAngle !== undefined) {
        // `textangle` turns the text counter-clockwise, and page y runs down: 90 reads up the page.
        const radians = (line.textAngle * Math.PI) / 180;
        return { x: roundUnit(Math.cos(radians)), y: roundUnit(-Math.sin(radians)) };
    }
    if (line.baseline) {
        const length = Math.hypot(1, line.baseline.slope);
        return { x: 1 / length, y: line.baseline.slope / length };
    }
    return UPRIGHT;
}

/** Drops the rounding residue of a right angle's sine or cosine. */
function roundUnit(value: number) {
    return Math.round(value * 1e9) / 1e9;
}

function measure(box: THocrBox, axis: IAxis): IExtent {
    const [left, top, right, bottom] = box;
    const alongX = [left * axis.x, right * axis.x];
    const alongY = [top * axis.y, bottom * axis.y];
    const acrossX = [-left * axis.y, -right * axis.y];
    const acrossY = [top * axis.x, bottom * axis.x];
    return {
        start: Math.min(alongX[0]!, alongX[1]!) + Math.min(alongY[0]!, alongY[1]!),
        end: Math.max(alongX[0]!, alongX[1]!) + Math.max(alongY[0]!, alongY[1]!),
        near: Math.min(acrossX[0]!, acrossX[1]!) + Math.min(acrossY[0]!, acrossY[1]!),
        far: Math.max(acrossX[0]!, acrossX[1]!) + Math.max(acrossY[0]!, acrossY[1]!),
    };
}

/**
 * Whether two stretches of one axis share ground: they overlap by more than
 * half the narrower one. Words that touch by a pixel or overhang a neighbour's
 * edge stay apart; a word inside a wider one shares it.
 */
function sharesExtent(aStart: number, aEnd: number, bStart: number, bEnd: number) {
    const overlap = Math.min(aEnd, bEnd) - Math.max(aStart, bStart);
    const narrower = Math.min(aEnd - aStart, bEnd - bStart);
    return narrower > 0 ? overlap * 2 > narrower : aStart < bEnd && bStart < aEnd;
}

/** Part of a recognized word: a run of one owner's letters, with the digits, punctuation and marks around them. */
interface IPiece {
    pass: number;
    /** The pass that owns the piece's script, or -1 for digits, punctuation and unselected scripts. */
    owner: number;
    /** The piece's place in its pass's logical reading order. */
    order: number;
    word: IHocrTextWord;
    /** Where the word's part before this one stood, when the word was split. */
    previous?: THocrBox;
    /** Where the word's part after this one stood, when the word was split. */
    next?: THocrBox;
}

interface IWorkLine {
    line: THocrTextLine;
    /** The pass whose line this is: Primary's, or a secondary pass's that Primary did not read. */
    anchor: number;
    axis: IAxis;
    /** Where the line stands: its own box, or the box of the words it keeps when it is part of a line Primary missed. */
    box: THocrBox;
    extent: IExtent;
    pieces: IPiece[];
}

interface IWorkParagraph {
    paragraph: IHocrParagraph;
    /** As for lines: Primary's paragraph, or one a secondary pass's unmatched lines brought. */
    anchor: number;
    box: THocrBox;
    lines: IWorkLine[];
}

interface IWorkBlock {
    box: THocrBox;
    paragraphs: IWorkParagraph[];
}

interface IFusion {
    passes: readonly IMultilingualHocrPass[];
    /** The pass that owns each selected script. */
    owners: ReadonlyMap<TOcrLanguageScript, number>;
    /** The language codes each pass's models read: its languages and the sub-languages their configs load. */
    closures: readonly ReadonlySet<string>[];
    directions: readonly TOcrLanguageDirection[];
    primaryDirection: TOcrLanguageDirection;
    /** The next logical position of each pass's pieces. */
    orders: number[];
    lexicons: readonly (IMultilingualLexicon | undefined)[];
}

/** The smallest box around `boxes`, read with a loop so a long page cannot overflow the call stack. */
function unionBoxes(boxes: Iterable<THocrBox>): THocrBox | null {
    let union: [number, number, number, number] | null = null;
    for (const box of boxes) {
        if (!union) {
            union = [box[0], box[1], box[2], box[3]];
            continue;
        }
        union[0] = Math.min(union[0], box[0]);
        union[1] = Math.min(union[1], box[1]);
        union[2] = Math.max(union[2], box[2]);
        union[3] = Math.max(union[3], box[3]);
    }
    return union;
}

function pieceBoxes(pieces: readonly IPiece[]) {
    const boxes: THocrBox[] = [];
    for (const piece of pieces) {
        boxes.push(piece.word.box);
    }
    return boxes;
}

function containsPoint(box: THocrBox, x: number, y: number) {
    return box[0] <= x && x <= box[2] && box[1] <= y && y <= box[3];
}

function createWorkLine(line: THocrTextLine, anchor: number, axis: IAxis, pieces: IPiece[], box: THocrBox = line.box): IWorkLine {
    return { line, anchor, axis, box, extent: measure(box, axis), pieces };
}

/**
 * Splits a word where its letters change owner: a right-to-left pass that
 * writes a Latin letter inside a Hebrew word gives the Latin to the Latin
 * pass's ruling. Digits, punctuation and combining marks stay with the letter
 * before them, or after them at the word's start. Each part gets its share of
 * the word's box along the line, by the characters that take width, in the
 * word's direction, and remembers where its neighbouring parts stood so the
 * token can be joined again. A word of one owner stays whole.
 */
function splitWord(word: IHocrTextWord, pass: number, axis: IAxis, fusion: IFusion): IPiece[] {
    const chars = [...word.text];
    const runs: { start: number; end: number; owner: number }[] = [];
    chars.forEach((char, index) => {
        const script = readCharScript(char);
        const owner = script === undefined ? -1 : (fusion.owners.get(script) ?? -1);
        const run = runs.at(-1);
        if (!run) {
            runs.push({ start: index, end: index + 1, owner });
        } else if (owner === -1 || owner === run.owner) {
            run.end = index + 1;
        } else if (run.owner === -1) {
            run.owner = owner;
            run.end = index + 1;
        } else {
            runs.push({ start: index, end: index + 1, owner });
        }
    });
    const nextOrder = () => {
        fusion.orders[pass] = (fusion.orders[pass] ?? 0) + 1;
        return fusion.orders[pass];
    };
    if (runs.length <= 1) {
        return [{ pass, owner: runs[0]?.owner ?? -1, order: nextOrder(), word }];
    }
    const spacingBefore = [0];
    for (const char of chars) {
        spacingBefore.push(spacingBefore.at(-1)! + (ZERO_WIDTH.test(char) ? 0 : 1));
    }
    const spacing = spacingBefore.at(-1)!;
    const vertical = Math.abs(axis.y) > Math.abs(axis.x);
    const [left, top, right, bottom] = word.box;
    const low = vertical ? top : left;
    const high = vertical ? bottom : right;
    // A word's characters run along the line's axis, against it in a right-to-left word.
    const ascending = (vertical ? axis.y : axis.x) > 0 !== (word.direction === 'rtl');
    const at = (index: number) => Math.round(((high - low) * spacingBefore[index]!) / spacing);
    const boxes = runs.map((run): THocrBox => {
        const from = ascending ? low + at(run.start) : high - at(run.end);
        const to = ascending ? low + at(run.end) : high - at(run.start);
        return vertical ? [left, from, right, to] : [from, top, to, bottom];
    });
    return runs.map((run, index): IPiece => {
        const previous = boxes[index - 1];
        const next = boxes[index + 1];
        return {
            pass,
            owner: run.owner,
            order: nextOrder(),
            word: { ...word, text: chars.slice(run.start, run.end).join(''), box: boxes[index]! },
            ...(previous === undefined ? {} : { previous }),
            ...(next === undefined ? {} : { next }),
        };
    });
}

/**
 * The line a secondary pass's word belongs to: a line it shares a band across
 * the line's direction with, preferring one whose span holds the word's
 * centre, then the nearest line of the block whose column holds it. A word in
 * another column finds no line there, so two columns never merge into one
 * line.
 */
function findSkeletonLine(blocks: readonly IWorkBlock[], box: THocrBox) {
    let best: { line: IWorkLine; inside: boolean; gap: number; overlap: number } | null = null;
    for (const block of blocks) {
        for (const paragraph of block.paragraphs) {
            for (const line of paragraph.lines) {
                const word = measure(box, line.axis);
                const { extent } = line;
                if (!sharesExtent(word.near, word.far, extent.near, extent.far)) {
                    continue;
                }
                const centre = (word.start + word.end) / 2;
                const inside = extent.start <= centre && centre <= extent.end;
                if (!inside) {
                    const column = measure(block.box, line.axis);
                    if (centre < column.start || column.end < centre) {
                        continue;
                    }
                }
                const overlap = Math.min(word.far, extent.far) - Math.max(word.near, extent.near);
                const gap = inside ? 0 : Math.max(extent.start - centre, centre - extent.end);
                const isBetter =
                    !best ||
                    (inside && !best.inside) ||
                    (inside === best.inside && (gap < best.gap || (gap === best.gap && overlap > best.overlap)));
                if (isBetter) {
                    best = { line, inside, gap, overlap };
                }
            }
        }
    }
    return best?.line;
}

/** Snaps a line's axis to the nearest cardinal direction so block-level column checks do not drift with small baseline slopes. */
function columnAxis(axis: IAxis): IAxis {
    if (Math.abs(axis.y) > Math.abs(axis.x)) {
        return { x: 0, y: axis.y > 0 ? 1 : -1 };
    }
    return { x: axis.x < 0 ? -1 : 1, y: 0 };
}

function blockColumnAxis(block: IWorkBlock): IAxis {
    return columnAxis(block.paragraphs[0]?.lines[0]?.axis ?? UPRIGHT);
}

/**
 * Divides the words of a line Primary missed at the gutters between Primary's
 * columns: blocks side by side that share no column. A box that reaches into
 * both columns of a gutter is a misread of two columns' rows, not a word of
 * either, and is dropped.
 */
function splitAtColumns(pieces: IPiece[], axis: IAxis, blocks: readonly IWorkBlock[]): IPiece[][] {
    const layoutAxis = columnAxis(axis);
    const columns = blocks.map((block) => measure(block.box, layoutAxis));
    const gutters: [number, number][] = [];
    columns.forEach((a, index) => {
        for (let other = index + 1; other < columns.length; other += 1) {
            const b = columns[other]!;
            const sideBySide = Math.min(a.far, b.far) > Math.max(a.near, b.near);
            // The tail of a running title can overlap the beginning of a
            // column. Only an actual gap can split a later row in two.
            if (sideBySide && (a.end <= b.start || b.end <= a.start)) {
                gutters.push([index, other]);
            }
        }
    });
    if (gutters.length === 0) {
        return [pieces];
    }
    const entries = pieces.map((piece) => ({ piece, extent: measure(piece.word.box, layoutAxis) }));
    entries.sort((a, b) => a.extent.start - b.extent.start || a.extent.end - b.extent.end);
    const parts: IPiece[][] = [];
    let part: IPiece[] = [];
    let lastColumns: boolean[] | null = null;
    for (const { piece, extent } of entries) {
        const inColumns = columns.map((column) => sharesExtent(extent.start, extent.end, column.start, column.end));
        if (gutters.some(([a, b]) => inColumns[a] && inColumns[b])) {
            continue;
        }
        const previous = lastColumns;
        if (previous && gutters.some(([a, b]) => (previous[a] && inColumns[b]) || (previous[b] && inColumns[a]))) {
            parts.push(part);
            part = [];
        }
        part.push(piece);
        if (inColumns.includes(true)) {
            lastColumns = inColumns;
        }
    }
    if (part.length > 0) {
        parts.push(part);
    }
    return parts;
}

/** Whether block `a` comes before block `b` in a reading order running in `direction` along `axis`. */
function readsBefore(a: THocrBox, b: THocrBox, direction: TOcrLanguageDirection, axis: IAxis = UPRIGHT) {
    const aExtent = measure(a, axis);
    const bExtent = measure(b, axis);
    if (sharesExtent(aExtent.start, aExtent.end, bExtent.start, bExtent.end)) {
        return aExtent.near < bExtent.near;
    }
    return direction === 'rtl' ? aExtent.end > bExtent.end : aExtent.start < bExtent.start;
}

function insertInOrder<T>(items: T[], item: T, position: (entry: T) => number) {
    const index = items.findIndex((entry) => position(entry) > position(item));
    items.splice(index < 0 ? items.length : index, 0, item);
}

interface IUnmatchedLine {
    paragraph: IHocrParagraph;
    line: IWorkLine;
}

/**
 * Places the lines of one secondary block that no skeleton line took: into
 * the skeleton paragraph or block that holds them, or as a new block per
 * column where Primary's reading order puts it. Placed lines join the
 * skeleton, so a later pass matches them as it matches Primary's.
 */
function placeUnmatchedLines(blocks: IWorkBlock[], lines: readonly IUnmatchedLine[], fusion: IFusion) {
    const created: IWorkBlock[] = [];
    const newParagraphs = new Map<IWorkBlock, Map<IHocrParagraph, IWorkParagraph>>();
    for (const { paragraph, line } of lines) {
        const { box, axis } = line;
        const layoutAxis = columnAxis(axis);
        const x = (box[0] + box[2]) / 2;
        const y = (box[1] + box[3]) / 2;
        // Lines follow one another across their direction, top to bottom on an upright page.
        const position = (entryBox: THocrBox) => measure(entryBox, layoutAxis).near;
        const existing = blocks
            .flatMap((block) => block.paragraphs.map((entry) => ({ block, entry })))
            .find(({ entry }) => containsPoint(entry.box, x, y));
        if (existing) {
            insertInOrder(existing.entry.lines, line, (entry) => position(entry.box));
            existing.entry.box = unionBoxes([existing.entry.box, box])!;
            existing.block.box = unionBoxes([existing.block.box, box])!;
            continue;
        }
        let holder = blocks.find((block) => containsPoint(block.box, x, y));
        if (!holder) {
            const extent = measure(box, layoutAxis);
            holder = created.find((block) => {
                const column = measure(block.box, layoutAxis);
                return sharesExtent(column.start, column.end, extent.start, extent.end);
            });
        }
        if (!holder) {
            holder = { box, paragraphs: [] };
            created.push(holder);
        }
        const byParagraph = newParagraphs.get(holder) ?? new Map<IHocrParagraph, IWorkParagraph>();
        newParagraphs.set(holder, byParagraph);
        let target = byParagraph.get(paragraph);
        if (!target) {
            target = { paragraph, anchor: line.anchor, box, lines: [] };
            byParagraph.set(paragraph, target);
            insertInOrder(holder.paragraphs, target, (entry) => position(entry.box));
        }
        target.lines.push(line);
        target.box = unionBoxes([target.box, box])!;
        holder.box = unionBoxes([holder.box, box])!;
    }
    for (const block of created) {
        const layoutAxis = blockColumnAxis(block);
        const index = blocks.findIndex((entry) => readsBefore(block.box, entry.box, fusion.primaryDirection, layoutAxis));
        blocks.splice(index < 0 ? blocks.length : index, 0, block);
    }
}

interface ISpanEntry {
    piece: IPiece;
    extent: IExtent;
}

interface ISpan {
    entries: ISpanEntry[];
    start: number;
    end: number;
    winner: number;
    /** Per-pass character-weighted mean confidence across that pass's own-script pieces in this span. */
    scores: Map<number, number>;
    /**
     * The span whose script-decided run this span belongs to: itself when a
     * pass's own letters decided it, else the nearest such span on the line.
     * It picks both the reading of a span of digits and punctuation and the
     * direction and language those take.
     */
    run?: ISpan;
    /** The passes whose readings print like the winner's, when there are several (`findLookalikePasses`). */
    lookalikes?: ReadonlySet<number>;
}

/**
 * Groups a line's pieces, sorted along the line, into spans: the pieces
 * linked by shared extents. A wide misread and the several words read under
 * it share one span; words that merely touch do not.
 */
function groupSpans(entries: readonly ISpanEntry[]): ISpan[] {
    const parents = entries.map((_, index) => index);
    const root = (index: number) => {
        let found = index;
        while (parents[found] !== found) {
            found = parents[found]!;
        }
        let step = index;
        while (parents[step] !== found) {
            const next = parents[step]!;
            parents[step] = found;
            step = next;
        }
        return found;
    };
    // Only pieces that reach past this one's start can share its extent.
    let reaching: number[] = [];
    entries.forEach((entry, index) => {
        reaching = reaching.filter((other) => entries[other]!.extent.end > entry.extent.start);
        for (const other of reaching) {
            const { start, end } = entries[other]!.extent;
            if (sharesExtent(start, end, entry.extent.start, entry.extent.end)) {
                parents[root(index)] = root(other);
            }
        }
        reaching.push(index);
    });
    const spans: ISpan[] = [];
    const byRoot = new Map<number, ISpan>();
    entries.forEach((entry, index) => {
        const key = root(index);
        let span = byRoot.get(key);
        if (!span) {
            span = { entries: [], start: entry.extent.start, end: entry.extent.end, winner: -1, scores: new Map() };
            byRoot.set(key, span);
            spans.push(span);
        }
        span.entries.push(entry);
        span.start = Math.min(span.start, entry.extent.start);
        span.end = Math.max(span.end, entry.extent.end);
    });
    return spans;
}

/**
 * Letters a Latin, Cyrillic or Greek reader takes for one another, grouped by
 * shape. A letter can share shapes with several groups: Cyrillic `ь` prints as
 * Latin `b`, or as `B` in a bold face; a Cyrillic lowercase letter is cut
 * like a small capital, so the Latin reader reads `все` as `BCE`; and that
 * reader takes `и` for the `H` it reads `н` as.
 */
const LOOKALIKE_GROUPS = [
    'AАΑа',
    'aа',
    'BВΒвЬь',
    'bЬь',
    'CСϹcсϲ',
    'EЕΕе',
    'eе',
    'ëё',
    'HНΗни',
    'IІΙlӀӏ',
    'iі',
    'JЈ',
    'jј',
    'KКΚк',
    'kкκ',
    'MМΜм',
    'NΝ',
    'nп',
    'OОΟoоο',
    'PРΡр',
    'pрρ',
    'rг',
    'SЅsѕ',
    'TТΤт',
    'uи',
    'vνυ',
    'XХΧxхχ',
    'YУΥу',
    'yу',
    'ZΖ',
] as const;

const LOOKALIKE_SHAPES: ReadonlyMap<string, readonly number[]> = (() => {
    const shapes = new Map<string, number[]>();
    LOOKALIKE_GROUPS.forEach((group, index) => {
        for (const letter of group) {
            shapes.set(letter, [...(shapes.get(letter) ?? []), index]);
        }
    });
    return shapes;
})();

/** Cyrillic letters a Latin reader spells with two letters: `вольт` reads as `BOJIBT`. */
const LOOKALIKE_DIGRAPHS: ReadonlyMap<string, readonly string[]> = new Map([
    ['л', ['JI']],
    ['Л', ['JI']],
    ['ы', ['bI']],
    ['Ы', ['bI', 'BI']],
    ['ю', ['IO']],
    ['Ю', ['IO']],
]);

function printsAlike(a: string, b: string) {
    if (a === b) {
        return true;
    }
    const shapes = LOOKALIKE_SHAPES.get(b);
    return shapes !== undefined && (LOOKALIKE_SHAPES.get(a)?.some((shape) => shapes.includes(shape)) ?? false);
}

/** Whether `letter` prints as the two characters `pair` starts with. */
function printsAsPair(letter: string, pair: readonly string[]) {
    return (LOOKALIKE_DIGRAPHS.get(letter) ?? []).some(
        (spelling) => pair.length >= 2 && printsAlike(spelling[0]!, pair[0]!) && printsAlike(spelling[1]!, pair[1]!),
    );
}

/** Whether two readings could be the same print: letter by letter, a Cyrillic digraph letter against two, other characters equal. */
function looksAlike(a: string, b: string) {
    const left = [...a];
    const right = [...b];
    const width = right.length + 1;
    const reached = new Uint8Array((left.length + 1) * width);
    reached[0] = 1;
    for (let i = 0; i <= left.length; i += 1) {
        for (let j = 0; j <= right.length; j += 1) {
            if (!reached[i * width + j]) {
                continue;
            }
            if (i < left.length && j < right.length && printsAlike(left[i]!, right[j]!)) {
                reached[(i + 1) * width + j + 1] = 1;
            }
            if (i < left.length && printsAsPair(left[i]!, right.slice(j, j + 2))) {
                reached[(i + 1) * width + j + 2] = 1;
            }
            if (j < right.length && printsAsPair(right[j]!, left.slice(i, i + 2))) {
                reached[(i + 2) * width + j + 1] = 1;
            }
        }
    }
    return reached[left.length * width + right.length] === 1;
}

/** A pass's pieces in a span, in its reading order. */
function spanPieces(span: ISpan, pass: number) {
    const pieces: IPiece[] = [];
    for (const { piece } of span.entries) {
        if (piece.pass === pass) {
            pieces.push(piece);
        }
    }
    return pieces.sort((a, b) => a.order - b.order);
}

/**
 * A pass's reading of a span as one string without spaces, or null when it
 * holds no letters or letters of a script no pass owns.
 */
function readSpanText(span: ISpan, pass: number) {
    let text = '';
    for (const piece of spanPieces(span, pass)) {
        if (piece.owner !== pass && LETTER.test(piece.word.text)) {
            return null;
        }
        text += piece.word.text;
    }
    text = text.normalize('NFC').replace(/\s/gu, '');
    return countLetters(text) > 0 ? text : null;
}

/**
 * The passes whose reading of a span prints like the winner's, the winner
 * among them, when there are two or more. Each reader is sure of its own
 * alphabet, so their confidences say nothing about which script is printed:
 * a Latin reader reads Cyrillic `на` as `Ha` and `вольт` as `BOJIBT` at over
 * 80 per cent.
 */
function findLookalikePasses(span: ISpan): ReadonlySet<number> | undefined {
    if (span.winner < 0) {
        return undefined;
    }
    const reading = readSpanText(span, span.winner);
    if (reading === null) {
        return undefined;
    }
    const passes = new Set([span.winner]);
    for (const pass of span.scores.keys()) {
        const other = pass === span.winner ? null : readSpanText(span, pass);
        if (other !== null && looksAlike(reading, other)) {
            passes.add(pass);
        }
    }
    return passes.size > 1 ? passes : undefined;
}

/** Shorter readings prove nothing: the English dictionary holds nearly every two-letter string and many three-letter ones. */
const LEXICON_MIN_LETTERS = 4;
/**
 * A Roman numeral of two or more letters is a Latin word whatever its line:
 * `XX век`. Only I, V and X: with C, L, D and M, Cyrillic `см.` and `мм` would
 * read as numerals.
 */
const ROMAN_NUMERAL = /^(?=[IVX]{2})X{0,3}(?:IX|IV|V?I{0,3})$/u;
const EDGE_NON_LETTERS = /^\P{L}+|\P{L}+$/gu;

function inLexicon(lexicon: IMultilingualLexicon, word: string) {
    const lower = word.toLocaleLowerCase();
    return lexicon.has(word) || lexicon.has(lower) || lexicon.has(lower.charAt(0).toLocaleUpperCase() + lower.slice(1));
}

/** A pass's words in a span, without the punctuation around them. */
function spanWords(span: ISpan, pass: number) {
    return spanPieces(span, pass)
        .map((piece) => piece.word.text.normalize('NFC').replace(EDGE_NON_LETTERS, ''))
        .filter((word) => word.length > 0);
}

/** Whether a pass's words in a span, joined or each alone, are in its dictionary. */
function readsAsWord(words: readonly string[], lexicon: IMultilingualLexicon) {
    const joined = words.join('');
    return countLetters(joined) >= LEXICON_MIN_LETTERS && (inLexicon(lexicon, joined) || words.every((word) => inLexicon(lexicon, word)));
}

/**
 * The lookalike pass whose reading is a word: a Latin pass's Roman numeral,
 * else the one reading in its pass's dictionary, when every pass has one.
 */
function findWordReading(span: ISpan, lookalikes: ReadonlySet<number>, fusion: IFusion) {
    for (const pass of lookalikes) {
        if (fusion.passes[pass]!.script === 'latin' && ROMAN_NUMERAL.test(spanWords(span, pass).join(''))) {
            return pass;
        }
    }
    let found: number | undefined;
    for (const pass of lookalikes) {
        const lexicon = fusion.lexicons[pass];
        if (lexicon === undefined) {
            return undefined;
        }
        if (readsAsWord(spanWords(span, pass), lexicon)) {
            if (found !== undefined) {
                return undefined;
            }
            found = pass;
        }
    }
    return found;
}

/**
 * Decides the spans whose readings print alike in several scripts by what
 * surrounds them, not by confidence: the reading that alone is a word (a
 * Roman numeral, or in its dictionary), else the script of the nearest
 * firmly decided spans on the line when they agree and it is one of the
 * readings', else the script that dominates the page. Neighbours that
 * disagree mark a switch of script, so there the confidence winner stays, as
 * it does on a span with no such evidence.
 */
function resolveLookalikeSpans(spans: readonly ISpan[], dominant: number | undefined, fusion: IFusion) {
    const isFirm = (span: ISpan) => span.winner >= 0 && span.lookalikes === undefined;
    const nextFirm: (ISpan | undefined)[] = new Array<ISpan | undefined>(spans.length);
    let after: ISpan | undefined;
    for (let index = spans.length - 1; index >= 0; index -= 1) {
        nextFirm[index] = after;
        if (isFirm(spans[index]!)) {
            after = spans[index];
        }
    }
    let before: ISpan | undefined;
    spans.forEach((span, index) => {
        if (isFirm(span)) {
            before = span;
            return;
        }
        const { lookalikes } = span;
        if (!lookalikes) {
            return;
        }
        const word = findWordReading(span, lookalikes, fusion);
        if (word !== undefined) {
            span.winner = word;
            return;
        }
        const right = nextFirm[index];
        if (before && right && before.winner !== right.winner) {
            return;
        }
        // Neighbours in a script none of the readings is in leave it to the page.
        const context = [before?.winner ?? right?.winner, dominant].find((pass) => pass !== undefined && lookalikes.has(pass));
        if (context !== undefined) {
            span.winner = context;
        }
    });
}

/** A page's dominant script holds this share of the letters its firmly decided spans keep. */
const DOMINANT_SHARE = 0.85;
/** Fewer letters say too little about a page. */
const DOMINANT_MIN_LETTERS = 60;

/** The pass whose script dominates the page's firmly decided spans, if one does. */
function findDominantPass(lines: Iterable<readonly ISpan[]>) {
    const letters = new Map<number, number>();
    let total = 0;
    for (const spans of lines) {
        for (const span of spans) {
            if (span.winner < 0 || span.lookalikes !== undefined) {
                continue;
            }
            for (const { piece } of span.entries) {
                if (piece.pass === span.winner && piece.owner === span.winner) {
                    const count = countLetters(piece.word.text);
                    letters.set(span.winner, (letters.get(span.winner) ?? 0) + count);
                    total += count;
                }
            }
        }
    }
    for (const [pass, count] of letters) {
        if (total >= DOMINANT_MIN_LETTERS && count >= total * DOMINANT_SHARE) {
            return pass;
        }
    }
    return undefined;
}

/** High-confidence threshold above which an inline script switch incurs no continuity penalty. */
const HIGH_CONFIDENCE_SWITCH_THRESHOLD = 75;
/** Confidence-point continuity penalty for switching into a lower-confidence pass on the same line. */
const LINE_SCRIPT_SWITCH_PENALTY = 20;

/**
 * Computes each pass's character-weighted mean confidence across its own-script
 * pieces in `span` (neutral digits/punctuation never inflate a pass's script
 * score) and returns the local highest-scoring pass, ties to the earlier pass,
 * or -1 if no pass reads its own script in the span.
 */
function scoreSpanByScript(span: ISpan) {
    const totals = new Map<number, { weight: number; confidence: number }>();
    for (const { piece } of span.entries) {
        if (piece.owner !== piece.pass) {
            continue;
        }
        const weight = countSpacing(piece.word.text);
        if (weight <= 0) {
            continue;
        }
        const total = totals.get(piece.pass) ?? { weight: 0, confidence: 0 };
        totals.set(piece.pass, {
            weight: total.weight + weight,
            confidence: total.confidence + piece.word.confidence * weight,
        });
    }
    span.scores.clear();
    let best = -1;
    let bestMean = -1;
    for (const [pass, total] of totals) {
        const mean = total.confidence / total.weight;
        span.scores.set(pass, mean);
        if (mean > bestMean || (mean === bestMean && pass < best)) {
            best = pass;
            bestMean = mean;
        }
    }
    return best;
}

function clearSpan(span: ISpan) {
    span.winner = -1;
    span.scores.clear();
    delete span.run;
}

/**
 * Drops uncontested edge slivers: a span containing entries from only one pass
 * whose box strictly overlaps a surviving neighboring script-decided span won
 * by another pass at higher confidence. Processing candidates in descending
 * score order ensures every potential higher-scoring witness is decided before
 * it can justify dropping a lower-scoring span.
 */
function dropUncontestedEdgeSlivers(spans: readonly ISpan[]) {
    const candidates = spans
        .filter(
            (span) =>
                span.scores.size === 1 &&
                span.winner >= 0 &&
                span.entries.every((entry) => entry.piece.pass === span.winner) &&
                span.scores.get(span.winner)! < HIGH_CONFIDENCE_SWITCH_THRESHOLD,
        )
        .map((span) => ({ span, ownScore: span.scores.get(span.winner)! }))
        .toSorted((a, b) => b.ownScore - a.ownScore);
    const dropped = new Set<ISpan>();
    for (const { span, ownScore } of candidates) {
        const spanWidth = span.end - span.start;
        for (const other of spans) {
            if (other === span || dropped.has(other) || other.winner < 0 || other.winner === span.winner) {
                continue;
            }
            const overlap = Math.min(span.end, other.end) - Math.max(span.start, other.start);
            if (overlap > 0 && (spanWidth <= 0 || overlap * 4 >= spanWidth) && (other.scores.get(other.winner) ?? -1) > ownScore) {
                dropped.add(span);
                break;
            }
        }
    }
    dropped.forEach(clearSpan);
}

/**
 * Smooths script-decided spans along a line with a symmetric 1D Viterbi decode.
 * High-confidence (>= 75) winners switch freely; weaker passes pay a 20-point
 * transition/boundary penalty, and uncontested weak-pass fragments below 40
 * are dropped when another pass has strong support on the line.
 */
function resolveLineScriptCoherence(spans: readonly ISpan[]) {
    const decided = spans.filter((span) => span.scores.size > 0);
    if (decided.length <= 1) {
        return;
    }
    const strongPasses = new Set<number>();
    for (const span of decided) {
        if (span.winner >= 0 && (span.scores.get(span.winner) ?? -1) >= HIGH_CONFIDENCE_SWITCH_THRESHOLD) {
            strongPasses.add(span.winner);
        }
    }
    if (strongPasses.size > 0) {
        for (const span of decided) {
            if (
                span.scores.size === 1 &&
                span.winner >= 0 &&
                !strongPasses.has(span.winner) &&
                span.scores.get(span.winner)! < LINE_SCRIPT_SWITCH_PENALTY * 2
            ) {
                clearSpan(span);
            }
        }
    }
    const surviving = decided.filter((span) => span.scores.size > 0);
    if (surviving.length <= 1) {
        return;
    }
    const candidatesBySpan = surviving.map((span) => {
        const winScore = span.winner >= 0 ? span.scores.get(span.winner) : undefined;
        return winScore !== undefined && winScore >= HIGH_CONFIDENCE_SWITCH_THRESHOLD
            ? [...span.scores.entries()].filter(([, score]) => score === winScore)
            : [...span.scores.entries()];
    });
    const boundaryPenalty = (pass: number) => (strongPasses.size > 0 && !strongPasses.has(pass) ? LINE_SCRIPT_SWITCH_PENALTY : 0);
    const transitionPenalty = (fromPass: number, toPass: number) =>
        fromPass !== toPass && (!strongPasses.has(fromPass) || !strongPasses.has(toPass)) ? LINE_SCRIPT_SWITCH_PENALTY : 0;

    const dp: Map<number, { value: number; prev: number }>[] = [
        new Map(candidatesBySpan[0]!.map(([pass, score]) => [pass, { value: score - boundaryPenalty(pass), prev: -1 }])),
    ];

    for (let index = 1; index < surviving.length; index += 1) {
        const nextStates = new Map<number, { value: number; prev: number }>();
        for (const [pass, score] of candidatesBySpan[index]!) {
            let bestValue = Number.NEGATIVE_INFINITY;
            let bestPrev = -1;
            for (const [prevPass, prevState] of dp[index - 1]!) {
                const candidate = prevState.value + score - transitionPenalty(prevPass, pass);
                const samePrev = prevPass === pass;
                const sameBest = bestPrev === pass;
                if (
                    candidate > bestValue ||
                    (candidate === bestValue && ((samePrev && !sameBest) || (samePrev === sameBest && prevPass < bestPrev)))
                ) {
                    bestValue = candidate;
                    bestPrev = prevPass;
                }
            }
            nextStates.set(pass, { value: bestValue, prev: bestPrev });
        }
        dp.push(nextStates);
    }

    let current = -1;
    let bestEndValue = Number.NEGATIVE_INFINITY;
    for (const [pass, state] of dp.at(-1)!) {
        const total = state.value - boundaryPenalty(pass);
        if (total > bestEndValue || (total === bestEndValue && pass < current)) {
            bestEndValue = total;
            current = pass;
        }
    }

    for (let index = surviving.length - 1; index >= 0; index -= 1) {
        surviving[index]!.winner = current;
        current = dp[index]!.get(current)!.prev;
    }
}

/** The nearer of two script-decided spans by edge distance along the line; a tie goes to the line's own pass, then to the earlier span. */
function nearerRun(span: ISpan, before: ISpan | undefined, after: ISpan | undefined, anchor: number) {
    if (!before || !after) {
        return before ?? after;
    }
    const gapBefore = span.start - before.end;
    const gapAfter = after.start - span.end;
    if (gapBefore !== gapAfter) {
        return gapBefore < gapAfter ? before : after;
    }
    return after.winner === anchor && before.winner !== anchor ? after : before;
}

/**
 * Short Latin lookalikes can score well even on continuous Syriac type.
 * Require multiple independent, confident words before using line context.
 * Count letters, so vowel points do not give a pointed edition extra votes.
 */
function syriacBodyReader(pieces: readonly IPiece[], fusion: IFusion) {
    const syr = fusion.owners.get('syriac');
    const latin = fusion.owners.get('latin');
    if (syr === undefined || latin === undefined || fusion.passes.length !== 2) {
        return undefined;
    }
    let words = 0;
    let letters = 0;
    let latinLetters = 0;
    let supportingLetters = 0;
    let supportingWords = 0;
    for (const { pass, owner, word } of pieces) {
        if (pass === syr && owner === syr && word.confidence >= 45) {
            supportingLetters += countLetters(word.text);
            supportingWords++;
        }
        if (pass !== owner || word.confidence < HIGH_CONFIDENCE_SWITCH_THRESHOLD) {
            continue;
        }
        if (pass === syr) {
            words += 1;
            letters += countLetters(word.text);
        } else {
            latinLetters += countLetters(word.text);
        }
    }
    // On a degraded line the Syriac reader may recognize several
    // full words only moderately well. Use that context only if Latin
    // has no confident word at all, so genuine inline Latin survives.
    if (latinLetters === 0 && supportingWords >= 2 && supportingLetters >= 12) {
        return syr;
    }
    return words >= 3 && letters >= 12 && letters > 2 * latinLetters ? syr : undefined;
}

/**
 * One wide Syriac box can swallow a marginal capital. Split off the capital
 * only when the Latin pass also locates the word underneath, with clear
 * space between them. Keep the Syriac text and the two measured boxes.
 */
function separateMarginalCapital(entries: ISpanEntry[], syr: number, axis: IAxis) {
    if (axis.x < 0.99) {
        return;
    }
    const latin = entries.filter(({ piece }) => piece.pass !== syr);
    const marker = latin.at(-1)?.piece;
    const neighbor = latin.at(-2)?.piece;
    if (!marker || !neighbor || marker.word.confidence < HIGH_CONFIDENCE_SWITCH_THRESHOLD || !/^\p{Lu}$/u.test(marker.word.text)) {
        return;
    }
    const [left, top, right, bottom] = marker.word.box;
    const gap = left - neighbor.word.box[2];
    const edge = entries.findLast(({ piece }) => piece.pass === syr);
    if (!edge || edge.piece.owner !== syr || gap < (bottom - top) / 3) {
        return;
    }
    const [x, y, end, base] = edge.piece.word.box;
    if (x >= neighbor.word.box[2] || Math.abs(end - right) > gap / 2 || Math.abs(x - neighbor.word.box[0]) > gap / 2) {
        return;
    }
    const box: THocrBox = [x, y, neighbor.word.box[2], base];
    edge.piece = { ...edge.piece, word: { ...edge.piece.word, box } };
    edge.extent = measure(box, axis);
}

/** Keep decisive Latin readings and their adjacent phrase, even inside a Syriac line. */
function resolveSyriacBodySpans(spans: readonly ISpan[], syr: number, latin: number) {
    const latinConfidence = (span: ISpan | undefined) => (span?.winner === latin ? (span.scores.get(latin) ?? 0) : 0);
    spans.forEach((span, index) => {
        if (
            span.winner !== latin ||
            !span.scores.has(syr) ||
            latinConfidence(span) >= 90 ||
            (index === spans.length - 1 && span.entries.some(({ piece }) => piece.pass === latin && /^\p{Lu}$/u.test(piece.word.text)))
        ) {
            return;
        }
        const current = latinConfidence(span);
        const neighbor = Math.max(latinConfidence(spans[index - 1]), latinConfidence(spans[index + 1]));
        if (Math.min(current, neighbor) >= HIGH_CONFIDENCE_SWITCH_THRESHOLD && Math.max(current, neighbor) >= 85) {
            return;
        }
        span.winner = syr;
    });
}

/** A line's spans as their own readings decide them, before the page's lookalike spans are settled. */
interface ILineSpans {
    spans: ISpan[];
    /** The Syriac pass when it reads the line's body (`syriacBodyReader`). */
    syr: number | undefined;
}

/**
 * Decides each span of a line by its own readings. A pass's letters in a
 * script another selected pass owns never survive. The pass that reads its
 * own script in a span takes it; when several do, the higher
 * character-weighted confidence decides, ties going to the earlier pass, and
 * the line's coherence smooths the choices. Spans whose readings print alike
 * in several scripts are marked for `resolveLookalikeSpans`.
 */
function decideLineSpans(work: IWorkLine, fusion: IFusion): ILineSpans {
    const entries: ISpanEntry[] = [];
    for (const piece of work.pieces) {
        if (piece.owner === -1 || piece.owner === piece.pass) {
            entries.push({ piece, extent: measure(piece.word.box, work.axis) });
        }
    }
    entries.sort(
        (a, b) =>
            a.extent.start - b.extent.start || a.extent.end - b.extent.end || a.piece.pass - b.piece.pass || a.piece.order - b.piece.order,
    );
    const syr = syriacBodyReader(work.pieces, fusion);
    if (syr !== undefined) {
        separateMarginalCapital(entries, syr, work.axis);
    }
    const spans = groupSpans(entries);
    for (const span of spans) {
        span.winner = scoreSpanByScript(span);
        if (span.winner >= 0) {
            span.run = span;
        }
    }
    dropUncontestedEdgeSlivers(spans);
    resolveLineScriptCoherence(spans);
    for (const span of spans) {
        const lookalikes = findLookalikePasses(span);
        if (lookalikes) {
            span.lookalikes = lookalikes;
        }
    }
    return { spans, syr };
}

/**
 * Keeps one pass's reading of each span of a line: the decided reading of a
 * span its own readings settle, the lookalike spans settled by their context
 * and the page's `dominant` script. Digits and punctuation belong to the run
 * they sit in: a span of them goes to the pass that took the nearest span a
 * script decided, and on a line without letters to the line's own pass,
 * Primary for its lines.
 */
function fuseLineWords(work: IWorkLine, { spans, syr }: ILineSpans, dominant: number | undefined, fusion: IFusion): IFusedLine {
    resolveLookalikeSpans(spans, dominant, fusion);
    if (syr !== undefined) {
        resolveSyriacBodySpans(spans, syr, fusion.owners.get('latin')!);
    }
    const following: (ISpan | undefined)[] = [];
    let after: ISpan | undefined;
    for (let index = spans.length - 1; index >= 0; index -= 1) {
        following[index] = after;
        after = spans[index]!.run === spans[index] ? spans[index] : after;
    }
    let before: ISpan | undefined;
    spans.forEach((span, index) => {
        if (span.run === span) {
            before = span;
            return;
        }
        // Dropped uncontested edge slivers stay dropped rather than becoming neutral spans.
        if (span.entries.some((entry) => entry.piece.owner >= 0)) {
            span.winner = -1;
            return;
        }
        const nextRun = following[index];
        const run = nearerRun(span, before, nextRun, work.anchor);
        const present = new Set<number>();
        const letterPasses = new Set<number>();
        let earliest = Infinity;
        let earliestLetterPass = Infinity;
        for (const { piece } of span.entries) {
            present.add(piece.pass);
            earliest = Math.min(earliest, piece.pass);
            if (LETTER.test(piece.word.text)) {
                letterPasses.add(piece.pass);
                earliestLetterPass = Math.min(earliestLetterPass, piece.pass);
            }
        }
        const other = run === before ? nextRun : before;
        const chosen = run && present.has(run.winner) ? run : other && present.has(other.winner) ? other : undefined;
        if (chosen) {
            span.run = chosen;
            span.winner = chosen.winner;
        } else if (
            syr !== undefined &&
            span.entries.length === 1 &&
            span.entries[0]!.piece.word.confidence >= HIGH_CONFIDENCE_SWITCH_THRESHOLD &&
            /^\(\d+\)$/u.test(span.entries[0]!.piece.word.text)
        ) {
            // A parenthesized reference only one reader saw has no competing reading.
            span.winner = span.entries[0]!.piece.pass;
        } else if (run) {
            span.winner = letterPasses.size > 0 ? (letterPasses.has(work.anchor) ? work.anchor : earliestLetterPass) : -1;
        } else {
            span.winner = present.has(work.anchor) ? work.anchor : earliest;
            // No surrounding script can decide an isolated folio. A reader
            // that sees one weak digit may have missed most of the number.
            if (spans.length === 1 && span.entries.length === 2 && present.size === 2) {
                const primary = span.entries.find(({ piece }) => piece.pass === span.winner)!.piece;
                const otherReading = span.entries.find(({ piece }) => piece.pass !== span.winner)!.piece;
                if (
                    primary.word.confidence < 40 &&
                    otherReading.word.confidence >= 85 &&
                    /^\d$/u.test(primary.word.text) &&
                    /^\d{2,}$/u.test(otherReading.word.text)
                ) {
                    span.winner = otherReading.pass;
                }
            }
        }
    });

    const labels = labelPieces(spans, fusion);
    const kept: IPiece[] = [];
    for (const span of spans) {
        if (span.winner < 0) {
            continue;
        }
        for (const { piece } of span.entries) {
            if (piece.pass === span.winner) {
                kept.push(piece);
            }
        }
    }
    const label = labelContainer(kept, work.anchor, work.line, fusion);
    // Consecutive spans one pass won read in that pass's own order; the runs follow the line's direction.
    const runs: IPiece[][] = [];
    let runPass = -1;
    for (const span of label.direction === 'rtl' ? spans.toReversed() : spans) {
        if (span.winner < 0) {
            continue;
        }
        if (span.winner !== runPass || runs.length === 0) {
            runs.push([]);
            runPass = span.winner;
        }
        const run = runs.at(-1)!;
        for (const { piece } of span.entries) {
            if (piece.pass === span.winner) {
                run.push(piece);
            }
        }
    }
    const ordered: IPiece[] = [];
    for (const run of runs) {
        for (const piece of run.toSorted((a, b) => a.order - b.order)) {
            ordered.push(piece);
        }
    }
    return { words: joinTokenParts(ordered, labels, work.axis), pieces: ordered, label };
}

type TContainerLabel = Pick<IHocrParagraph, 'direction' | 'lang'>;

interface IFusedLine {
    words: IHocrTextWord[];
    pieces: IPiece[];
    label: TContainerLabel;
}

/** A word's language as its pass read it when any model of the pass reads that language, else the pass's first language. */
function readPassLanguage(word: IHocrTextWord, pass: number, fusion: IFusion) {
    return word.lang !== undefined && fusion.closures[pass]!.has(word.lang) ? word.lang : fusion.passes[pass]!.languages[0];
}

function ownLabel(piece: IPiece, fusion: IFusion): TContainerLabel {
    const lang = readPassLanguage(piece.word, piece.pass, fusion);
    return { direction: fusion.directions[piece.pass]!, ...(lang === undefined ? {} : { lang }) };
}

/**
 * Gives each kept piece its direction and language. Letters a selected pass
 * owns take those of the script's pass. Letters of a script no pass owns keep
 * those the engine gave them. Digits and punctuation take those of the
 * nearest owned letters in their span's run, the same run that chose their
 * reading, or their own when the line has no such run.
 */
function labelPieces(spans: readonly ISpan[], fusion: IFusion) {
    const labels = new Map<IPiece, TContainerLabel>();
    // A line's entries hold only letters their own pass owns, besides neutral pieces.
    const isOwned = (entry: ISpanEntry) => entry.piece.owner >= 0;
    for (const span of spans) {
        if (span.winner < 0) {
            continue;
        }
        const kept = span.entries.filter((entry) => entry.piece.pass === span.winner);
        let outside: TContainerLabel | undefined;
        if (span.run && span.run !== span) {
            // The run lies to one side: its letters nearest this span are its last ones before it or its first ones after it.
            const runLetters = span.run.entries.filter((entry) => entry.piece.pass === span.run!.winner && isOwned(entry));
            const closest =
                span.run.start < span.start
                    ? runLetters.reduce((best, entry) => (entry.extent.end >= best.extent.end ? entry : best))
                    : runLetters[0]!;
            outside = ownLabel(closest.piece, fusion);
        }
        const nearest = span.run === span ? findNearestLetters(kept, isOwned) : [];
        kept.forEach((entry, index) => {
            const { piece } = entry;
            if (piece.owner >= 0) {
                labels.set(piece, ownLabel(piece, fusion));
            } else if (LETTER.test(piece.word.text)) {
                labels.set(piece, { direction: piece.word.direction, ...(piece.word.lang === undefined ? {} : { lang: piece.word.lang }) });
            } else if (outside) {
                labels.set(piece, outside);
            } else if (nearest[index]) {
                labels.set(piece, ownLabel(nearest[index].piece, fusion));
            } else {
                const lang = readPassLanguage(piece.word, piece.pass, fusion);
                labels.set(piece, { direction: piece.word.direction, ...(lang === undefined ? {} : { lang }) });
            }
        });
    }
    return labels;
}

/** For each of a script-decided span's kept entries, the owned letters nearest it by edge distance, ties to the earlier. */
function findNearestLetters(kept: readonly ISpanEntry[], isOwned: (entry: ISpanEntry) => boolean) {
    const after: (ISpanEntry | undefined)[] = [];
    let next: ISpanEntry | undefined;
    for (let index = kept.length - 1; index >= 0; index -= 1) {
        after[index] = next;
        next = isOwned(kept[index]!) ? kept[index] : next;
    }
    const nearest: (ISpanEntry | undefined)[] = [];
    let before: ISpanEntry | undefined;
    kept.forEach((entry, index) => {
        const following = after[index];
        if (!before || !following) {
            nearest.push(before ?? following);
        } else {
            nearest.push(entry.extent.start - before.extent.end <= following.extent.start - entry.extent.end ? before : following);
        }
        before = isOwned(entry) ? entry : before;
    });
    return nearest;
}

/**
 * The kept pieces as words, a token's parts joined again: consecutive pieces
 * of one direction where one stands where the other's word continued, as when
 * both passes read `β-decay` whole and each kept the part in its own script.
 */
function joinTokenParts(ordered: readonly IPiece[], labels: ReadonlyMap<IPiece, TContainerLabel>, axis: IAxis) {
    const words: IHocrTextWord[] = [];
    let tail: IPiece | undefined;
    let langLetters = 0;
    for (const piece of ordered) {
        const label = labels.get(piece)!;
        const { lang: _lang, ...rest } = piece.word;
        const word: IHocrTextWord = { ...rest, direction: label.direction, ...(label.lang === undefined ? {} : { lang: label.lang }) };
        const letters = countLetters(word.text);
        const previous = words.at(-1);
        if (previous && tail && previous.direction === word.direction && continuesToken(tail, piece, axis)) {
            const { lang: previousLang, ...joined } = previous;
            const lang = letters > langLetters ? word.lang : previousLang;
            langLetters = Math.max(langLetters, letters);
            words[words.length - 1] = {
                ...joined,
                text: previous.text + word.text,
                box: unionBoxes([previous.box, word.box])!,
                confidence: Math.min(previous.confidence, word.confidence),
                ...(lang === undefined ? {} : { lang }),
            };
        } else {
            words.push(word);
            langLetters = letters;
        }
        tail = piece;
    }
    return words;
}

/** Whether `b` stands where the token `a` was split from continued, or `a` where `b`'s token began. */
function continuesToken(a: IPiece, b: IPiece, axis: IAxis) {
    const stands = (box: THocrBox, piece: IPiece) => {
        const expected = measure(box, axis);
        const actual = measure(piece.word.box, axis);
        return sharesExtent(expected.start, expected.end, actual.start, actual.end);
    };
    return (a.next !== undefined && stands(a.next, b)) || (b.previous !== undefined && stands(b.previous, a));
}

/**
 * A line's or paragraph's direction and language: its own while the pass it
 * came from still holds genuine ownership, else those of the main reader.
 * Primary yields to a dominant other script when Primary kept only weak
 * fragments, a short opposite-direction token or a Latin aside in Syriac text.
 */
function labelContainer(pieces: readonly IPiece[], anchor: number, own: TContainerLabel, fusion: IFusion): TContainerLabel {
    const stats = new Map<number, { letters: number; strong: boolean }>();
    for (const piece of pieces) {
        if (piece.owner < 0) {
            continue;
        }
        const entry = stats.get(piece.pass) ?? { letters: 0, strong: false };
        entry.letters += countLetters(piece.word.text);
        if (piece.owner === piece.pass && piece.word.confidence >= HIGH_CONFIDENCE_SWITCH_THRESHOLD) {
            entry.strong = true;
        }
        stats.set(piece.pass, entry);
    }
    let main = anchor;
    let most = 0;
    for (const [pass, { letters }] of stats) {
        if (letters > most || (letters === most && pass < main)) {
            main = pass;
            most = letters;
        }
    }
    const anchorStat = stats.get(anchor);
    const mainStat = stats.get(main);
    const overwhelmed =
        anchorStat !== undefined &&
        mainStat !== undefined &&
        fusion.directions[anchor] !== fusion.directions[main] &&
        ((anchorStat.letters <= 2 && mainStat.letters >= anchorStat.letters * 4) || syriacBodyReader(pieces, fusion) === main);
    const reader =
        main === anchor || (anchorStat && anchorStat.letters > 0 && (!mainStat?.strong || anchorStat.strong) && !overwhelmed)
            ? anchor
            : main;
    if (reader === anchor) {
        return own.lang === undefined ? { direction: own.direction } : { direction: own.direction, lang: own.lang };
    }
    const lang = fusion.passes[reader]!.languages[0];
    return { direction: fusion.directions[reader]!, ...(lang === undefined ? {} : { lang }) };
}

/** The line around its kept words, its baseline moved so it still runs through the same pixels. */
function rebuildLine(
    { lang: _lang, ...line }: THocrTextLine,
    words: IHocrTextWord[],
    label: TContainerLabel,
    axis: IAxis,
): THocrTextLine | null {
    const wordBox = unionBoxes(words.map((word) => word.box));
    if (!wordBox) {
        return null;
    }
    // The words set the line's length; across its direction it keeps its own height.
    const box: THocrBox =
        Math.abs(axis.y) > Math.abs(axis.x)
            ? [Math.min(wordBox[0], line.box[0]), wordBox[1], Math.max(wordBox[2], line.box[2]), wordBox[3]]
            : [wordBox[0], Math.min(wordBox[1], line.box[1]), wordBox[2], Math.max(wordBox[3], line.box[3])];
    if (line.baseline) {
        const { slope, intercept } = line.baseline;
        const y = line.box[3] + intercept + slope * (box[0] - line.box[0]);
        return { ...line, ...label, box, words, baseline: { slope, intercept: y - box[3] } };
    }
    return { ...line, ...label, box, words };
}

function hasForeignLetters(page: IHocrPage, pass: number, fusion: IFusion) {
    return page.blocks.some((block) =>
        block.paragraphs.some((paragraph) =>
            paragraph.lines.some((line) =>
                line.words.some((word) =>
                    [...word.text].some((char) => {
                        const script = readCharScript(char);
                        const owner = script === undefined ? undefined : fusion.owners.get(script);
                        return owner !== undefined && owner !== pass;
                    }),
                ),
            ),
        ),
    );
}

function fusePage(pages: readonly (IHocrPage | undefined)[], fusion: IFusion): IHocrPage | null {
    const frame = pages.find((page) => page !== undefined);
    if (!frame) {
        return null;
    }
    const readers = pages.flatMap((page, pass) => (page && page.blocks.length > 0 ? [pass] : []));
    if (readers.length === 0) {
        return pages[0] ?? frame;
    }
    if (readers.length === 1 && !hasForeignLetters(pages[readers[0]!]!, readers[0]!, fusion)) {
        return pages[readers[0]!]!;
    }

    const blocks: IWorkBlock[] = (pages[0]?.blocks ?? []).map((block) => ({
        box: block.box,
        paragraphs: block.paragraphs.map((paragraph) => ({
            paragraph,
            anchor: 0,
            box: paragraph.box,
            lines: paragraph.lines.map((line) => {
                const axis = readLineAxis(line);
                return createWorkLine(
                    line,
                    0,
                    axis,
                    line.words.flatMap((word) => splitWord(word, 0, axis, fusion)),
                );
            }),
        })),
    }));
    pages.forEach((page, pass) => {
        if (pass === 0 || !page) {
            return;
        }
        const unmatched: IUnmatchedLine[][] = [];
        for (const block of page.blocks) {
            const blockLines: IUnmatchedLine[] = [];
            for (const paragraph of block.paragraphs) {
                for (const line of paragraph.lines) {
                    const axis = readLineAxis(line);
                    const left: IPiece[] = [];
                    for (const word of line.words) {
                        const target = findSkeletonLine(blocks, word.box);
                        const into = target ? target.pieces : left;
                        for (const piece of splitWord(word, pass, axis, fusion)) {
                            into.push(piece);
                        }
                    }
                    // A line no skeleton line took keeps only what its pass may write; digits left
                    // over from a foreign-script misreading go with it.
                    for (const part of splitAtColumns(left, axis, blocks)) {
                        const kept = part.filter((piece) => piece.owner === -1 || piece.owner === pass);
                        if (kept.some((piece) => piece.owner === pass) || (kept.length > 0 && kept.length === part.length)) {
                            blockLines.push({ paragraph, line: createWorkLine(line, pass, axis, kept, unionBoxes(pieceBoxes(kept))!) });
                        }
                    }
                }
            }
            if (blockLines.length > 0) {
                unmatched.push(blockLines);
            }
        }
        for (const lines of unmatched) {
            placeUnmatchedLines(blocks, lines, fusion);
        }
    });

    const decided = new Map<IWorkLine, ILineSpans>();
    for (const block of blocks) {
        for (const paragraph of block.paragraphs) {
            for (const line of paragraph.lines) {
                decided.set(line, decideLineSpans(line, fusion));
            }
        }
    }
    const dominant = findDominantPass([...decided.values()].map((line) => line.spans));
    const fusedBlocks = blocks.flatMap((block): IHocrTextBlock[] => {
        const paragraphs = block.paragraphs.flatMap((entry): IHocrParagraph[] => {
            const fused = entry.lines.map((work) => ({ work, ...fuseLineWords(work, decided.get(work)!, dominant, fusion) }));
            const lines = fused.flatMap(({ work, words, label }) => rebuildLine(work.line, words, label, work.axis) ?? []);
            const box = unionBoxes(lines.map((line) => line.box));
            if (!box) {
                return [];
            }
            const { lang: _lang, ...paragraph } = entry.paragraph;
            const label = labelContainer(
                fused.flatMap((line) => line.pieces),
                entry.anchor,
                entry.paragraph,
                fusion,
            );
            return [{ ...paragraph, ...label, box, lines }];
        });
        const box = unionBoxes(paragraphs.map((paragraph) => paragraph.box));
        return box ? [{ box, paragraphs }] : [];
    });
    const base = pages[0] ?? frame;
    return { box: base.box, width: base.width, height: base.height, blocks: fusedBlocks };
}

/**
 * Fuses the script passes of `planMultilingualScriptPasses`, Primary's first,
 * page by page. Primary's blocks, paragraphs and lines are the skeleton and
 * keep their direction and order; each secondary word joins the skeleton line
 * it lies on, and secondary lines Primary did not read are divided at
 * Primary's column gutters and placed where Primary's reading order puts
 * them. Each line keeps, span by span, the reading of the pass that owns the
 * script written there (`fuseLineWords`). A page only one pass read, holding
 * no letters another pass owns, comes back as that pass read it.
 */
export function fuseMultilingualHocrPages(passes: readonly IMultilingualHocrPass[]): IHocrPage[] {
    const primary = passes[0];
    if (!primary) {
        return [];
    }
    if (passes.length === 1) {
        return [...primary.pages];
    }
    const owners = new Map<TOcrLanguageScript, number>();
    passes.forEach((pass, index) => {
        if (!owners.has(pass.script)) {
            owners.set(pass.script, index);
        }
    });
    const directions = passes.map((pass) => (pass.languages[0] ? requireOcrLanguage(pass.languages[0]).direction : 'ltr'));
    const fusion: IFusion = {
        passes,
        owners,
        closures: passes.map((pass) => new Set<string>(withOcrModelSublanguages(pass.languages))),
        directions,
        primaryDirection: directions[0]!,
        orders: passes.map(() => 0),
        lexicons: passes.map((pass) => pass.lexicon),
    };
    let pageCount = 0;
    for (const pass of passes) {
        pageCount = Math.max(pageCount, pass.pages.length);
    }
    const fused: IHocrPage[] = [];
    for (let index = 0; index < pageCount; index += 1) {
        const page = fusePage(
            passes.map((pass) => pass.pages[index]),
            fusion,
        );
        if (page) {
            fused.push(page);
        }
    }
    return fused;
}
