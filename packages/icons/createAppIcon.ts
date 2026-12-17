import { defineComponent, h, type PropType } from 'vue';
import type { IBundledIcon } from './types';

const CLASS_NAME_PATTERN = /^i-([a-z0-9]+(?:-[a-z0-9]+)*?)-(.+)$/u;
const KNOWN_PREFIXES = ['circle-flags', 'simple-icons', 'ph', 'evb'] as const satisfies readonly string[];

/**
 * Accepts the bundle key (`ph:x`) or the class-style name (`i-ph-x`) the
 * templates use. Prefixes may contain a hyphen, so the known ones are tried
 * longest first.
 */
export function resolveBundledIconName(name: string) {
    if (name.includes(':')) {
        return name;
    }
    for (const prefix of KNOWN_PREFIXES) {
        if (name.startsWith(`i-${prefix}-`)) {
            return `${prefix}:${name.slice(prefix.length + 3)}`;
        }
    }
    const match = CLASS_NAME_PATTERN.exec(name);
    return match ? `${match[1]}:${match[2]}` : name;
}

/**
 * Builds the inline SVG `<AppIcon>` component over a pre-built icon bundle
 * whose internal SVG IDs were prefixed at build time.
 */
export function createAppIcon(bundle: Readonly<Record<string, IBundledIcon>>) {
    return defineComponent({
        name: 'AppIcon',
        props: {
            name: { type: String, required: true },
            /** `svg` keeps a block-level box for icons that fill their container. */
            mode: { type: String as PropType<'css' | 'svg'>, default: 'css' },
        },
        setup(props, { attrs }) {
            return () => {
                const key = resolveBundledIconName(props.name);
                const icon = bundle[key];
                if (!icon) {
                    return null;
                }
                return h('svg', {
                    xmlns: 'http://www.w3.org/2000/svg',
                    viewBox: icon.viewBox,
                    // Presentation attributes give the default 1em box the lowest
                    // precedence, so any class that sizes the icon wins.
                    width: '1em',
                    height: '1em',
                    // A labelled icon is an image; any other icon is decoration.
                    ...(attrs['aria-label'] ? { role: 'img' } : { 'aria-hidden': 'true' }),
                    focusable: 'false',
                    ...icon.attributes,
                    // `i-<prefix>-<name>` identifies the glyph for tests and diagnostics.
                    class: ['iconify', `i-${key.replace(':', '-')}`, props.mode === 'svg' && 'iconify--block'],
                    innerHTML: icon.body,
                });
            };
        },
    });
}
