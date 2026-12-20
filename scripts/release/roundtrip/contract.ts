import * as v from 'valibot';
import { scenarioSchema } from './scenarios';

export const RESULT_PREFIX = 'ROUNDTRIP-RESULT ';
const digest = v.pipe(v.string(), v.regex(/^[a-f0-9]{64}$/u));
const role = v.picklist(['legacy', 'native']);
const path = v.pipe(v.string(), v.regex(/^external\/(?!.*(?:\.\.|\\))[^\0]+$/u));

export const writerSchema = v.strictObject({ writer: role, scenario: scenarioSchema, end: v.picklist(['exit', 'crash']) });

export const readerSchema = v.object({
    version: v.literal(1),
    reader: role,
    mode: v.picklist(['inspect', 'recover']),
    settings: v.object({
        present: v.boolean(),
        author: v.boolean(),
        nightly: v.boolean(),
        extension: v.boolean(),
        recovery: v.nullable(v.picklist(['corrupt', 'unsupported', 'unreadable'])),
    }),
    recentFiles: v.array(path),
    checkpoints: v.array(v.string()),
    removedDocuments: v.number(),
    documents: v.array(
        v.object({
            id: v.string(),
            dirty: v.boolean(),
            destination: path,
            destinationDigest: digest,
            current: digest,
            revision: v.number(),
            drafts: v.nullable(digest),
            history: v.array(v.object({ id: v.number(), digest })),
            pendingPublish: v.boolean(),
            unsettled: v.number(),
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
