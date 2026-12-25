import { androidAppUpdateStatusSchema, updateChannelSchema, updateChannelStateSchema } from '@contracts/updatesPlatformFeature';
import * as v from 'valibot';

export const ANDROID_BRIDGE_ABI_VERSION = 9;
export const ANDROID_MIN_WEBVIEW_MAJOR = 124;

const empty = v.strictObject({});
const started = v.strictObject({ started: v.boolean() });
const id = v.pipe(v.string(), v.nonEmpty(), v.maxLength(256));
const size = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const name = v.pipe(v.string(), v.nonEmpty(), v.maxLength(4096));
const safeFileName = v.pipe(name, v.regex(/^[^/\\]+$/));
const mime = v.pipe(v.string(), v.maxLength(256));
const mediaStoreUri = v.pipe(v.string(), v.regex(/^content:\/\/media\/[A-Za-z0-9._~/-]{1,512}$/));
const contentWitnessV2 = v.pipe(v.string(), v.regex(/^content-v2:(?:0:|(?:[1-9]\d*):[0-9a-f]{64})$/));
const documentFields = {
    id,
    name,
    mime,
    size,
    persisted: v.boolean(),
    modified: size,
    ownedUri: v.optional(mediaStoreUri),
};
const documents = v.strictObject({ files: v.array(v.strictObject(documentFields)) });
const savedFile = v.strictObject({
    id: v.pipe(v.string(), v.uuid()),
    name: safeFileName,
    mime,
    size,
    persisted: v.literal(false),
    modified: size,
});

const jobId = v.pipe(v.string(), v.uuid());
const jobKey = v.strictObject({ id: jobId });
const pauseReasons = ['interrupted', 'thermal', 'saver', 'battery', 'visibility', 'timeout'] as const;
export const engineJobEvent = v.strictObject({ route: v.picklist(['job', 'document', 'updates']) });
const engineStatus = v.strictObject({
    visible: v.boolean(),
    job: v.optional(
        v.strictObject({
            id: jobId,
            kind: v.string(),
            phase: v.picklist(['queued', 'running', 'paused', 'complete', 'failed']),
            completed: v.optional(size),
            total: v.optional(size),
            size: v.optional(size),
            reason: v.optional(v.picklist(pauseReasons)),
            code: v.optional(v.string()),
            message: v.optional(v.string()),
        }),
    ),
    report: v.optional(v.unknown()),
});

// The native plugin resolves all successful methods with JSON objects, even
// acknowledgements. The ABI emitter includes the validation rules in the lock.
export const ANDROID_BRIDGE_METHODS = {
    markBundleHealthy: { input: empty, output: empty },
    openExternal: {
        input: v.strictObject({ url: v.pipe(v.string(), v.regex(/^(?:https?:\/\/|mailto:)/)) }),
        output: empty,
    },
    pickDocuments: {
        // `open` picks are documents to open: if Android reclaims EVB while the picker is up,
        // the shell delivers them once after restart. Other picks ask the reader to choose again.
        input: v.strictObject({ multiple: v.boolean(), accept: v.string(), purpose: v.optional(v.picklist(['open'])) }),
        output: documents,
    },
    takeDocumentIntent: { input: empty, output: documents },
    // A picker result that arrived after Android recreated EVB and could not be resumed.
    takeDocumentNotice: {
        input: empty,
        output: v.strictObject({
            notice: v.optional(
                v.variant('kind', [
                    v.strictObject({ kind: v.literal('pick-interrupted') }),
                    v.strictObject({ kind: v.literal('save-interrupted'), name }),
                ]),
            ),
        }),
    },
    beginDocument: {
        input: v.strictObject({
            name,
            mime,
            purpose: v.picklist(['save', 'save-downloads', 'print', 'share', 'engine', 'ocr-model']),
            size,
            targetUri: v.optional(mediaStoreUri),
            expectedWitness: v.optional(contentWitnessV2),
        }),
        output: v.strictObject({
            id: v.pipe(v.string(), v.maxLength(256)),
            uri: v.optional(mediaStoreUri),
            conflict: v.optional(v.boolean()),
        }),
    },
    finishDocument: {
        input: v.strictObject({ id, abort: v.boolean(), returnFile: v.optional(v.boolean()) }),
        output: v.strictObject({
            ok: v.boolean(),
            file: v.optional(savedFile),
            savedUri: v.optional(mediaStoreUri),
            savedName: v.optional(safeFileName),
            replaced: v.optional(v.boolean()),
        }),
    },
    statDocument: {
        input: v.strictObject({ uri: mediaStoreUri }),
        output: v.strictObject({
            exists: v.boolean(),
            witness: v.optional(contentWitnessV2),
            name: v.optional(safeFileName),
        }),
    },
    submitEngine: {
        input: v.strictObject({ kind: v.string(), options: v.unknown(), inputs: v.array(jobId) }),
        output: jobKey,
    },
    engineStatus: { input: empty, output: engineStatus },
    resumeEngine: { input: jobKey, output: jobKey },
    cancelEngine: { input: jobKey, output: empty },
    acknowledgeEngine: { input: jobKey, output: empty },
    promptEngine: {
        input: v.strictObject({ reason: v.picklist([...pauseReasons, 'complete', 'failed', 'review']) }),
        output: v.strictObject({ action: v.picklist(['resume', 'discard', 'ok', 'later']) }),
    },
    getUpdateChannel: { input: empty, output: v.strictObject(updateChannelStateSchema.entries) },
    setUpdateChannel: {
        input: v.strictObject({ channel: updateChannelSchema }),
        output: v.strictObject(updateChannelStateSchema.entries),
    },
    getUpdateState: { input: empty, output: androidAppUpdateStatusSchema },
    checkUpdate: { input: empty, output: started },
    downloadUpdate: { input: empty, output: started },
    installUpdate: {
        input: v.strictObject({ expectedVersion: v.optional(v.pipe(v.string(), v.nonEmpty(), v.maxLength(128))) }),
        output: started,
    },
    deferUpdate: { input: empty, output: empty },
    skipUpdateVersion: { input: v.strictObject({ version: v.pipe(v.string(), v.nonEmpty(), v.maxLength(128)) }), output: empty },
} as const;
