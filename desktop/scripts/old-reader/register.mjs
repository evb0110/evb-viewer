// Lets the Electron file-access modules load in plain Node for the old-reader check: `electron` resolves to
// a stub whose `app` answers paths inside the check's own folder. Nothing else is replaced.
import { registerHooks } from 'node:module';

const stub = new URL('./electron-stub.mjs', import.meta.url).href;
registerHooks({
    resolve(specifier, context, next) {
        return specifier === 'electron' ? { url: stub, shortCircuit: true } : next(specifier, context);
    },
});
