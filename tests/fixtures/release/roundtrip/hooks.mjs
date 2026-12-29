// Loaded with `--import` in each legacy child. The frozen app uses the sandbox Electron stub.
import { registerHooks } from 'node:module';

const stubUrl = new URL('./electronStub.mjs', import.meta.url).href;

registerHooks({
    resolve(specifier, context, nextResolve) {
        if (specifier === 'electron') {
            return { url: stubUrl, format: 'module', shortCircuit: true };
        }
        if (specifier.endsWith('/old-reader/generated/app.mjs')) {
            // The external import is relative to the adapter sources here, even when the bundle lives on another drive.
            const path = process.env.RT_RELEASE === 'older' ? specifier.replace(/app\.mjs$/u, 'older.mjs') : specifier;
            return nextResolve(new URL(path, import.meta.url).href, context);
        }
        return nextResolve(specifier, context);
    },
});
