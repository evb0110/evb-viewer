// Loaded with `--import` before tsx in every round-trip child: resolves the bare `electron` specifier to the sandbox
// stub. Every other specifier, `@electron/*` source included, resolves as it does in the app.
import { registerHooks } from 'node:module';

const stubUrl = new URL('./electronStub.mjs', import.meta.url).href;

registerHooks({
    resolve(specifier, context, nextResolve) {
        if (specifier === 'electron') {
            return { url: stubUrl, format: 'module', shortCircuit: true };
        }
        return nextResolve(specifier, context);
    },
});
