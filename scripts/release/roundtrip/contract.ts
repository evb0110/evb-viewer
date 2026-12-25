import * as v from 'valibot';
import { scenarioSchema } from './scenarios';

/** What the reader's own app would show of the unsaved work. */
const annotationSchema = v.record(v.string(), v.unknown());
const workSchema = v.object({
    /** With the text of an open editor in place of the accepted one. */
    annotations: v.array(annotationSchema),
    /**
     * The editors that are open, each with its annotation as it is without the editor: what Cancel goes back to.
     * Null when only the editor holds the annotation.
     */
    editors: v.array(v.object({ annotationId: v.string(), accepted: v.nullable(annotationSchema) })),
    /** Only the parts the draft changes: one that is there and empty was removed, an absent one was not touched. */
    metadata: v.object({
        bookmarks: v.optional(v.unknown()),
        pageLabels: v.optional(v.unknown()),
        openingPage: v.optional(v.unknown()),
    }),
    /** Stored editors whose text the app shows nowhere. */
    lostEditors: v.number(),
});
export type TObservedWork = v.InferOutput<typeof workSchema>;

export const RESULT_PREFIX = 'ROUNDTRIP-RESULT ';
const digest = v.pipe(v.string(), v.regex(/^[a-f0-9]{64}$/u));
const role = v.picklist(['legacy', 'native']);
export type TRole = v.InferOutput<typeof role>;
const path = v.pipe(v.string(), v.regex(/^external\/(?!.*(?:\.\.|\\))[^\0]+$/u));

export const writerSchema = v.strictObject({ writer: role, scenario: scenarioSchema, end: v.picklist(['exit', 'crash']) });

/**
 * To claim is to recover and then store the work again, as the reader's own app does while the document is open. To
 * cancel is to claim after Cancel in every open editor; the report then shows the work without them. Only labels have
 * Cancel in both apps.
 */
export const readerModeSchema = v.picklist(['inspect', 'recover', 'claim', 'cancel']);
export type TReaderMode = v.InferOutput<typeof readerModeSchema>;

export const readerSchema = v.object({
    version: v.literal(1),
    reader: role,
    mode: readerModeSchema,
    settings: v.object({
        present: v.boolean(),
        author: v.boolean(),
        nightly: v.boolean(),
        extension: v.boolean(),
        recovery: v.nullable(v.picklist(['corrupt', 'unsupported', 'unreadable'])),
    }),
    recentFiles: v.array(path),
    /** The documents that exist and that a window record names. */
    checkpoints: v.array(v.string()),
    /** Window records that cannot be read, and names of documents that are gone. */
    strays: v.object({ unreadable: v.number(), dangling: v.number() }),
    removedDocuments: v.number(),
    documents: v.array(
        v.object({
            id: v.string(),
            dirty: v.boolean(),
            destination: path,
            /** Null while the file cannot be reached. */
            destinationDigest: v.nullable(digest),
            /** Null while a document without bytes of its own cannot reach its file. */
            current: v.nullable(digest),
            revision: v.number(),
            drafts: v.nullable(digest),
            /** Null while inspecting, which replays nothing, and without drafts an app can replay. */
            work: v.nullable(workSchema),
            history: v.array(v.object({ id: v.number(), digest })),
            pendingPublish: v.boolean(),
            unsettled: v.number(),
            /** The app knows the file has a password, so it asks before a Save writes it without one. */
            protected: v.boolean(),
        }),
    ),
});
export type TObservation = v.InferOutput<typeof readerSchema>;

export function childResult<T extends v.GenericSchema>(stdout: string, schema: T): v.InferOutput<T> {
    const lines = stdout.split('\n').filter((line) => line.startsWith(RESULT_PREFIX));
    if (lines.length !== 1 || !lines[0]) {
        throw new Error('Expected one child result');
    }
    return v.parse(schema, JSON.parse(lines[0].slice(RESULT_PREFIX.length)));
}
