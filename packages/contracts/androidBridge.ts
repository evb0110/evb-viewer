import { appUpdateStatusSchema, updateChannelSchema, updateChannelStateSchema } from '@contracts/updatesPlatformFeature';
import * as v from 'valibot';

export const ANDROID_BRIDGE_ABI_VERSION = 6;
export const ANDROID_MIN_WEBVIEW_MAJOR = 124;

const empty = v.strictObject({});
const started = v.strictObject({ started: v.boolean() });
const id = v.pipe(v.string(), v.nonEmpty(), v.maxLength(256));
const size = v.pipe(v.number(), v.safeInteger(), v.minValue(0));
const name = v.pipe(v.string(), v.nonEmpty(), v.maxLength(4096));
const mime = v.pipe(v.string(), v.maxLength(256));
const documentFields = { id, name, mime, size, persisted: v.boolean(), modified: size };
const documents = v.strictObject({ files: v.array(v.strictObject(documentFields)) });
const savedFile = v.strictObject({
    ...documentFields,
    id: v.pipe(v.string(), v.uuid()),
    name: v.pipe(name, v.regex(/^[^/\\]+$/)),
    persisted: v.literal(false),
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
        input: v.strictObject({ name, mime, purpose: v.picklist(['save', 'print', 'share']), size }),
        output: v.strictObject({ id: v.pipe(v.string(), v.maxLength(256)) }),
    },
    finishDocument: {
        input: v.strictObject({ id, abort: v.boolean(), returnFile: v.optional(v.boolean()) }),
        output: v.strictObject({ ok: v.boolean(), file: v.optional(savedFile) }),
    },
    getUpdateChannel: { input: empty, output: v.strictObject(updateChannelStateSchema.entries) },
    setUpdateChannel: {
        input: v.strictObject({ channel: updateChannelSchema }),
        output: v.strictObject(updateChannelStateSchema.entries),
    },
    getUpdateState: { input: empty, output: appUpdateStatusSchema },
    checkUpdate: { input: empty, output: started },
    downloadUpdate: { input: empty, output: started },
    installUpdate: {
        input: v.strictObject({ expectedVersion: v.optional(v.pipe(v.string(), v.nonEmpty(), v.maxLength(128))) }),
        output: started,
    },
    deferUpdate: { input: empty, output: empty },
    skipUpdateVersion: { input: v.strictObject({ version: v.pipe(v.string(), v.nonEmpty(), v.maxLength(128)) }), output: empty },
} as const;
