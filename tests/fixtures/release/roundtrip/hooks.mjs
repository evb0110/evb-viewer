// Loaded with `--import` before tsx in every round-trip child: resolves the bare `electron` specifier to the sandbox
// stub and, when the harness asks for the older release, the frozen app to that one. Every other specifier resolves as usual.
import { registerHooks } from 'node:module';

const stubUrl = new URL('./electronStub.mjs', import.meta.url).href;

registerHooks({
    resolve(specifier, context, nextResolve) {
        if (specifier === 'electron') {
            return { url: stubUrl, format: 'module', shortCircuit: true };
        }
        if (process.env.RT_RELEASE === 'older' && specifier.endsWith('/old-reader/generated/app.mjs')) {
            return nextResolve(specifier.replace(/app\.mjs$/u, 'older.mjs'), context);
        }
        return nextResolve(specifier, context);
    },
});
