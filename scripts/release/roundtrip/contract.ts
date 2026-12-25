import * as v from 'valibot';
import { scenarioSchema } from './scenarios';

/** What the reader's own app would show of the unsaved work. */
const workSchema = v.object({
    annotations: v.array(v.record(v.string(), v.unknown())),
    /** Only the parts the draft changes: one that is there and empty was removed, an absent one was not touched. */
    metadata: v.object({
        bookmarks: v.optional(v.unknown()),
        pageLabels: v.optional(v.unknown()),
        openingPage: v.optional(v.unknown()),
    }),
    /** Open editors whose text the app could not put back. */
    lostEditors: v.number(),
});
export type TObservedWork = v.InferOutput<typeof workSchema>;

export const RESULT_PREFIX = 'ROUNDTRIP-RESULT ';
const digest = v.pipe(v.string(), v.regex(/^[a-f0-9]{64}$/u));
const role = v.picklist(['legacy', 'native']);
const path = v.pipe(v.string(), v.regex(/^external\/(?!.*(?:\.\.|\\))[^\0]+$/u));

export const writerSchema = v.strictObject({ writer: role, scenario: scenarioSchema, end: v.picklist(['exit', 'crash']) });

/** To claim is to recover and then store the work again, as the reader's own app does while the document is open. */
export const readerModeSchema = v.picklist(['inspect', 'recover', 'claim']);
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
