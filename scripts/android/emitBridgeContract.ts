import { writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { ANDROID_BRIDGE_ABI_VERSION, ANDROID_BRIDGE_METHODS, ANDROID_MIN_WEBVIEW_MAJOR, engineJobEvent } from '@contracts/androidBridge';
import { WEB_STORAGE_SCHEMA } from '@contracts/webStorageSchema';

import { toJsonSchema } from '@valibot/to-json-schema';

export function emitBridgeContract() {
    return JSON.stringify({
        bridgeAbi: ANDROID_BRIDGE_ABI_VERSION,
        minWebViewMajor: ANDROID_MIN_WEBVIEW_MAJOR,
        methods: Object.keys(ANDROID_BRIDGE_METHODS).sort(),
        events: { engineJob: toJsonSchema(engineJobEvent) },
        storageSchema: WEB_STORAGE_SCHEMA,
        // JSON numbers are already finite; Valibot checks finiteness for JS callers too.
        schemas: Object.fromEntries(
            Object.entries(ANDROID_BRIDGE_METHODS).map(([method, schema]) => [
                method,
                { input: toJsonSchema(schema.input), output: toJsonSchema(schema.output, { ignoreActions: ['finite'] }) },
            ]),
        ),
    });
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    const json = emitBridgeContract();
    if (process.argv[2]) {
        writeFileSync(process.argv[2], json);
    } else {
        process.stdout.write(json);
    }
}
