import assert from 'node:assert/strict';
import * as v from 'valibot';
import type { TObservedWork, TRole } from './contract';

/** Every kind of unsaved work the native app records, as one table both writers perform and both readers must show. */
export const workScenarioSchema = v.picklist([
    'draft-ink-crash',
    'draft-shapes-crash',
    'draft-picture-crash',
    'draft-comment-crash',
    'draft-comments-crash',
    'draft-highlight-crash',
    'draft-highlight-comment-crash',
    'draft-text-box-crash',
    'draft-text-box-reopened-crash',
    'draft-metadata-crash',
    'draft-metadata-removed-crash',
    'draft-bookmarks-removed-crash',
    'draft-saved-crash',
    'draft-raced-save-crash',
    'draft-saved-label-crash',
    'draft-saved-label-style-crash',
    'draft-page-change-crash',
    'draft-recognized-crash',
    'draft-decrypted-crash',
]);
export type TWorkScenario = v.InferOutput<typeof workScenarioSchema>;

/** One annotation as the user sees it: both apps' field names, positions as fractions of the page. */
interface IWorkAnnotation {
    readonly kind: 'shape' | 'placed-image' | 'note' | 'text-markup' | 'text-box';
    readonly pageIndex: number;
    readonly author: string;
    readonly [field: string]: unknown;
}

/** What a document says beside its annotations. */
interface IWorkMetadata {
    readonly bookmarks: readonly unknown[];
    readonly pageLabels: readonly unknown[];
    /** One-based; `null` is no opening page of its own. */
    readonly openingPage: number | null;
}

interface IWork {
    /** Added on top of the saved ones. */
    readonly added: readonly IWorkAnnotation[];
    /** So many of the last added annotations still have their editor open when the app dies: their text is only typed. */
    readonly editing?: number;
    /** The text the first of those had when it was accepted, before its editor was opened again. */
    readonly accepted?: string;
    /** What becomes of the saved notes, by their order in `SAVED`. Kept as they are when absent. */
    readonly saved?: readonly [string, null];
    /** The released app read the file again after a Save that ended while the saved notes were being changed. */
    readonly raced?: true;
    /**
     * The saved label got the accepted text, if there is one; then its editor was opened again for another text, size
     * and colour, and is still open when the app dies.
     */
    readonly label?: { readonly accepted?: string; readonly text: string; readonly fontSize: number; readonly color: string };
    /** The parts the user changed; the others stay as `READ` has them and out of the draft. */
    readonly metadata?: Partial<IWorkMetadata>;
    /**
     * The bytes were rewritten before the work, by a page change, or under it, by a finished text recognition, or the
     * file has a password and the open itself made a decrypted copy.
     */
    readonly rewrite?: 'before' | 'recognized' | 'decrypted';
}

const author = 'Round Trip';
const identifiedSchema = v.object({ identity: v.object({ id: v.string() }) });

function savedNote(id: string, pdfRef: string, contents: string, left: number) {
    return {
        kind: 'note',
        identity: { id, pdfRef },
        pageIndex: 0,
        revision: 0,
        persistedRevision: 0,
        deleted: false,
        createdAt: null,
        modifiedAt: null,
        author,
        contents,
        position: { left, top: 0.05, width: 20 / 600, height: 0.025 },
        color: '#ffd54f',
        open: false,
    } as const;
}
export const SAVED_LABEL = {
    kind: 'text-box',
    identity: { id: 'saved-label', pdfRef: '16 0 R' },
    pageIndex: 1,
    revision: 0,
    persistedRevision: 0,
    deleted: false,
    createdAt: null,
    modifiedAt: null,
    author,
    text: 'Saved label',
    rect: { left: 0.1, top: 0.7, width: 0.4, height: 0.05 },
    rotation: 0,
    fontSize: 14,
    color: '#111827',
} as const;
/**
 * What each app's read of the document reports. The bytes are opaque here, so these annotations stand in for that
 * read; every replay goes over them.
 */
export const SAVED = [
    savedNote('saved-note-one', '12 0 R', 'Saved before', 0.7),
    savedNote('saved-note-two', '14 0 R', 'Saved as well', 0.8),
    SAVED_LABEL,
] as const;

const bookmark = (title: string, pageIndex: number) =>
    ({ title, pageIndex, namedDest: null, bold: false, italic: false, color: null, items: [] }) as const;
/** The bookmarks, page labels and opening page the same read reports. */
export const READ = {
    bookmarks: [{ ...bookmark('Preface', 0), items: [bookmark('Thanks', 1)] }, bookmark('Text', 2)],
    pageLabels: [
        { startPage: 1, style: 'r', prefix: '', startNumber: 1 },
        { startPage: 3, style: 'D', prefix: '', startNumber: 1 },
    ],
    openingPage: 2,
} as const satisfies IWorkMetadata;

const PICTURE = {
    kind: 'raster',
    mimeType: 'image/png',
    // 40 by 20 pixels of one colour.
    dataBase64:
        'iVBORw0KGgoAAAANSUhEUgAAACgAAAAUCAIAAABwJOjsAAAAJElEQVR42mM4IWczIIhh1OJRi0ctHrV41OJRi0ctHrV45FgMACyWim4JHcH3AAAAAElFTkSuQmCC',
    byteLength: 93,
    sha256: '72da5a3f8b944175c37ad93720c4b673c8edb51227c4612df7116d80e8706b6e',
    width: 40,
    height: 20,
} as const;

const highlight = (contents: string) =>
    ({
        kind: 'text-markup',
        subtype: 'Highlight',
        pageIndex: 1,
        author,
        contents,
        quadPoints: [
            { left: 0.1, top: 0.5, width: 0.5, height: 0.02 },
            { left: 0.1, top: 0.53, width: 0.3, height: 0.02 },
        ],
        color: '#ffdf40',
        opacity: 0.5,
    }) as const;

const INK = {
    kind: 'shape',
    tool: 'draw',
    pageIndex: 0,
    author,
    strokes: [
        [
            { x: 0.1, y: 0.2 },
            { x: 0.25, y: 0.25 },
            { x: 0.35, y: 0.4 },
        ],
        [
            { x: 0.12, y: 0.3 },
            { x: 0.3, y: 0.3 },
        ],
    ],
    rect: { left: 0.1, top: 0.2, width: 0.25, height: 0.2 },
    strokeColor: '#2563eb',
    strokeWidth: 3,
    fill: null,
    opacity: 0.75,
} as const;

/** On a page of 600 by 800 points. */
export const WORK = {
    'draft-ink-crash': { added: [INK] },
    'draft-shapes-crash': {
        added: [
            {
                kind: 'shape',
                tool: 'rectangle',
                pageIndex: 0,
                author,
                rect: { left: 0.2, top: 0.2, width: 0.3, height: 0.2 },
                strokeColor: '#dc2626',
                strokeWidth: 2,
                fill: '#fef08a',
                opacity: 1,
            },
            {
                kind: 'shape',
                tool: 'arrow',
                pageIndex: 2,
                author,
                rect: { left: 0.1, top: 0.8, width: 0.4, height: 0.1 },
                points: [
                    { x: 0.1, y: 0.8 },
                    { x: 0.5, y: 0.9 },
                ],
                strokeColor: '#16a34a',
                strokeWidth: 1.5,
                fill: null,
                opacity: 1,
            },
        ],
    },
    'draft-picture-crash': {
        added: [
            {
                kind: 'placed-image',
                pageIndex: 0,
                author,
                rect: { left: 0.475, top: 0.490625, width: 0.05, height: 0.01875 },
                rotation: 0,
                image: PICTURE,
            },
        ],
    },
    'draft-comment-crash': {
        added: [
            {
                kind: 'note',
                pageIndex: 0,
                author,
                contents: 'A comment\nin two lines, with ünïcode',
                position: { left: 0.1, top: 0.1, width: 20 / 600, height: 0.025 },
                color: '#ffd54f',
                open: false,
            },
            {
                kind: 'note',
                pageIndex: 3,
                author,
                contents: 'Still being typed',
                position: { left: 0.5, top: 0.5, width: 20 / 600, height: 0.025 },
                color: '#ffd54f',
                open: false,
            },
        ],
        editing: 1,
    },
    'draft-comments-crash': {
        added: [0.2, 0.4, 0.6].map((left, index) => ({
            kind: 'note',
            pageIndex: index,
            author,
            contents: `Typed in window ${index + 1}`,
            position: { left, top: 0.5, width: 20 / 600, height: 0.025 },
            color: '#ffd54f',
            open: false,
        })),
        editing: 3,
    },
    'draft-highlight-crash': {
        added: [
            highlight(''),
            {
                ...highlight('An accepted comment'),
                subtype: 'Underline',
                pageIndex: 2,
                color: '#dc2626',
                opacity: 1,
            },
        ],
    },
    'draft-highlight-comment-crash': { added: [highlight('Typed on a highlight')], editing: 1 },
    'draft-text-box-crash': {
        added: [
            {
                kind: 'text-box',
                pageIndex: 0,
                author,
                text: 'An accepted label',
                rect: { left: 0.1, top: 0.3, width: 0.3, height: 0.05 },
                rotation: 0,
                fontSize: 14,
                color: '#111827',
            },
            {
                kind: 'text-box',
                pageIndex: 1,
                author,
                text: 'A label still being typed',
                rect: { left: 0.2, top: 0.4, width: 0.4, height: 0.05 },
                rotation: 0,
                fontSize: 18,
                color: '#111827',
            },
        ],
        editing: 1,
    },
    'draft-text-box-reopened-crash': {
        added: [
            {
                kind: 'text-box',
                pageIndex: 1,
                author,
                text: 'Typed after it was opened again',
                rect: { left: 0.2, top: 0.4, width: 0.4, height: 0.05 },
                rotation: 0,
                fontSize: 18,
                color: '#111827',
            },
        ],
        editing: 1,
        accepted: 'Accepted first',
    },
    'draft-metadata-crash': {
        added: [],
        metadata: {
            bookmarks: [
                {
                    title: 'Part one',
                    pageIndex: 0,
                    namedDest: null,
                    bold: true,
                    italic: false,
                    color: '#2563eb',
                    items: [
                        {
                            title: 'Chapter',
                            pageIndex: 4,
                            pageYRatio: 0.25,
                            namedDest: null,
                            bold: false,
                            italic: true,
                            color: null,
                            items: [],
                        },
                    ],
                },
            ],
            pageLabels: [
                { startPage: 1, style: 'r', prefix: '', startNumber: 1 },
                { startPage: 5, style: 'D', prefix: 'A-', startNumber: 1 },
            ],
            openingPage: 3,
        },
    },
    // On rewritten bytes nothing tells the app what the saved file held, so it must not take that for a change.
    'draft-metadata-removed-crash': {
        added: [],
        metadata: { bookmarks: [], pageLabels: [{ startPage: 1, style: 'D', prefix: '', startNumber: 1 }], openingPage: null },
        rewrite: 'before',
    },
    'draft-bookmarks-removed-crash': { added: [], metadata: { bookmarks: [] }, rewrite: 'before' },
    'draft-saved-crash': { added: [], saved: ['Changed after the last save', null] },
    'draft-raced-save-crash': { added: [], saved: ['Changed during the save', null], raced: true },
    'draft-saved-label-crash': {
        added: [],
        label: { accepted: 'Accepted first', text: 'Then typed again', fontSize: 19, color: '#dc2626' },
    },
    'draft-saved-label-style-crash': { added: [], label: { text: SAVED_LABEL.text, fontSize: 19, color: '#dc2626' } },
    'draft-page-change-crash': { added: [INK, highlight('')], saved: ['Changed after the pages', null], rewrite: 'before' },
    'draft-recognized-crash': { added: [INK, highlight('')], rewrite: 'recognized' },
    'draft-decrypted-crash': { added: [INK, highlight('')], rewrite: 'decrypted' },
} as const satisfies Readonly<Record<TWorkScenario, IWork>>;

export const workOf = (name: TWorkScenario): IWork => WORK[name];

/** Whether `actual` says what `expected` does; it may say more. Positions pass through each app's page arithmetic. */
function says(expected: unknown, actual: unknown): boolean {
    if (typeof expected === 'number') {
        return typeof actual === 'number' && Math.abs(expected - actual) < 1e-6;
    }
    if (Array.isArray(expected)) {
        return Array.isArray(actual) && expected.length === actual.length && expected.every((item, index) => says(item, actual[index]));
    }
    if (expected !== null && typeof expected === 'object') {
        if (actual === null || typeof actual !== 'object') {
            return false;
        }
        const fields = new Map(Object.entries(actual));
        return Object.entries(expected).every(([key, value]) => says(value, fields.get(key)));
    }
    return expected === actual;
}

const textField = (kind: IWorkAnnotation['kind']) => (kind === 'text-box' ? 'text' : 'contents');
const withText = (annotation: IWorkAnnotation, text: string) => ({ ...annotation, [textField(annotation.kind)]: text });

interface IExpected {
    /** With the text typed into its editor, if that is open. */
    readonly shown: IWorkAnnotation;
    /** The editor the crash left open. Its text before that was accepted, or null when there never was one. */
    readonly editor?: { readonly accepted: string | null };
}

function expectedWork({ added, editing = 0, accepted, saved, label }: IWork): readonly IExpected[] {
    const kept = SAVED.flatMap<IExpected>((note, index) => {
        if (note.kind === 'text-box') {
            const { kind, pageIndex, rect, rotation, text, fontSize, color } = note;
            const shown = { kind, pageIndex, author, rect, rotation, text, fontSize, color };
            if (!label) {
                return [{ shown }];
            }
            // The released app commits a colour or a size at once, so Cancel there takes back the text alone.
            return [
                {
                    shown: { ...shown, text: label.text, fontSize: label.fontSize, color: label.color },
                    editor: { accepted: label.accepted ?? text },
                },
            ];
        }
        const contents = saved ? (saved[index] ?? null) : note.contents;
        const { kind, pageIndex, position, color } = note;
        return contents === null ? [] : [{ shown: { kind, pageIndex, author, position, color, contents } }];
    });
    const first = added.length - editing;
    return [
        ...kept,
        ...added.map((shown, index) =>
            index < first ? { shown } : { shown, editor: { accepted: (index === first ? accepted : undefined) ?? null } },
        ),
    ];
}

/** Whether both apps can cancel every editor the scenario leaves open. */
export function canCancel(name: TWorkScenario) {
    const edited = expectedWork(workOf(name)).filter(({ editor }) => editor);
    return edited.length > 0 && edited.every(({ shown }) => shown.kind === 'text-box');
}

export interface IWorkHistory {
    /** The apps that have replayed the work since the crash, the observing one last. */
    readonly readers: readonly TRole[];
    /** Every open editor was cancelled. */
    readonly cancelled?: boolean;
    /** The observing app is v0.1.524. It has no opening page of a document, so it cannot show that a draft changes one. */
    readonly older?: boolean;
}

/**
 * The reader's app shows every annotation once, as the user left it, with the text typed into an open editor. That
 * text is still only typed: the editor is open and the accepted text is behind it. After Cancel only that is left.
 */
export function checkWork(
    name: TWorkScenario,
    observed: TObservedWork | null,
    { readers, cancelled = false, older = false }: IWorkHistory,
) {
    const work = workOf(name);
    assert.ok(observed, 'The unsaved work was not replayed');
    assert.equal(observed.lostEditors, 0, 'Lost the text of an open editor');
    const expected = expectedWork(work);
    const left = [...observed.annotations];
    const edited = new Map<unknown, Required<IExpected>>();
    for (const { shown, editor } of expected) {
        const wanted = cancelled && editor ? withText(shown, editor.accepted ?? '') : shown;
        const found = left.findIndex((annotation) => says(wanted, annotation));
        if (found === -1 && cancelled && editor?.accepted === null) {
            // Cancel in the native app takes a label away that was never accepted; the released app leaves it empty.
            continue;
        }
        assert.notEqual(found, -1, `Lost or changed: ${JSON.stringify(wanted)} among ${JSON.stringify(left)}`.slice(0, 4000));
        const [annotation] = left.splice(found, 1);
        if (editor) {
            edited.set(v.parse(identifiedSchema, annotation).identity.id, { shown, editor });
        }
    }
    assert.deepEqual(left, [], 'Annotations nobody made');
    // Only the released app takes over the typed comment of a markup without an editor.
    const editors = expected.filter(({ shown, editor }) => editor && !(readers.includes('legacy') && shown.kind === 'text-markup')).length;
    const open = cancelled ? 0 : editors;
    assert.equal(observed.editors.length, open, 'Text that is only typed counts as accepted, or the other way round');
    for (const { annotationId, accepted } of observed.editors) {
        const item = edited.get(annotationId);
        assert.ok(item, 'An open editor of an annotation nobody was editing');
        edited.delete(annotationId);
        if (name === 'draft-comments-crash' && readers.at(-1) === 'native') {
            assert.equal(accepted, null, 'A new comment entered history before it was accepted');
        }
        const before = withText(item.shown, item.editor.accepted ?? '');
        assert.ok(
            accepted === null ? item.editor.accepted === null && item.shown.kind !== 'text-markup' : says(before, accepted),
            `Lost the accepted state behind an open editor: ${JSON.stringify(before)} is ${JSON.stringify(accepted)}`.slice(0, 4000),
        );
    }
    if (!cancelled) {
        for (const { editor } of edited.values()) {
            assert.equal(editor.accepted, null, 'Text that is only typed replaced an accepted one');
        }
    }
    const metadata = Object.entries(work.metadata ?? {}).filter(([part]) => !(older && part === 'openingPage'));
    assert.deepEqual(observed.metadata, Object.fromEntries(metadata), 'Lost, changed or repeated page labels, bookmarks or opening page');
}
