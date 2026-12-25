// The desktop part of `pnpm run check:locales`, for the CI lane that has Node
// but no npm dependencies. Checks that desktop/src uses only existing keys.
import { registerHooks } from 'node:module';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

const root = new URL('../../', import.meta.url);
registerHooks({
    resolve(specifier, context, nextResolve) {
        const match = /^@(i18n-core|i18n-app|contracts)(?:\/([a-zA-Z0-9/]+))?$/u.exec(specifier);
        return nextResolve(match ? new URL(`packages/${match[1]}/${match[2] ?? 'index'}.ts`, root).href : specifier, context);
    },
});

const { checkDesktopLocaleTree, collectLeafPaths } = await import('../../scripts/checkDesktopLocales.ts');
const { default: schema } = await import('../../packages/i18n-app/messages/en.ts');

const errors = checkDesktopLocaleTree(fileURLToPath(root), new Set(collectLeafPaths(schema)));
if (errors.length > 0) {
    console.error(`Desktop locale check failed:\n\n${errors.map((error) => `- ${error}`).join('\n')}`);
    process.exit(1);
}
console.log('Desktop locale check passed.');
