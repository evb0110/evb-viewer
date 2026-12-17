import { addComponent, addTemplate, defineNuxtModule } from 'nuxt/kit';
import { fileURLToPath } from 'node:url';
import { buildIconBundle, type IIconBundleOptions } from './iconBundle';

export type { ICustomIconCollection, IIconBundleOptions } from './iconBundle';

const ICON_BUNDLE_ALIAS = '#evb-icons';

/**
 * Bundles the listed icons into the client at build time and registers
 * `<AppIcon name="i-ph-x">`. Every name is validated against its Iconify
 * collection when Nuxt loads, so a typo fails the build instead of rendering
 * an empty box.
 */
export default defineNuxtModule<IIconBundleOptions>({
    meta: { name: 'evb-icons', configKey: 'icons' },
    defaults: { icons: [], customCollections: [] },
    setup(options, nuxt) {
        const bundle = buildIconBundle(nuxt.options.rootDir, options);
        const typesPath = fileURLToPath(new URL('./types', import.meta.url));
        const template = addTemplate({
            filename: 'evb-icons.ts',
            getContents: () =>
                [
                    `import type { IBundledIcon } from ${JSON.stringify(typesPath)};`,
                    '',
                    `export const ICON_BUNDLE: Readonly<Record<string, IBundledIcon>> = ${JSON.stringify(bundle)};`,
                    '',
                ].join('\n'),
            write: true,
        });
        nuxt.options.alias[ICON_BUNDLE_ALIAS] = template.dst;
        addComponent({
            name: 'AppIcon',
            filePath: fileURLToPath(new URL('./AppIcon', import.meta.url)),
        });
    },
});
