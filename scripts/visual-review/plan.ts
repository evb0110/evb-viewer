import { parseArgs } from 'node:util';
import { LOCALE_CODES, type TLocale } from '@i18n-core';
import type { TAppTheme } from '@contracts/shared';
import { STATES, type IState } from './states';

export interface IProfile {
    readonly id: string;
    readonly width: number;
    readonly height: number;
    readonly theme: TAppTheme;
    readonly uiScale: 'default' | 'large';
    readonly touch: boolean;
    readonly forcedColors: boolean;
}

const WIDE = { width: 1440, height: 900, theme: 'light', uiScale: 'default', touch: false, forcedColors: false } as const satisfies Omit<
    IProfile,
    'id'
>;
export const PROFILES = [
    { id: 'wide', ...WIDE },
    { id: 'dark', ...WIDE, theme: 'dark' },
    { id: 'contrast', ...WIDE, forcedColors: true },
    { id: 'narrow', ...WIDE, width: 1024, height: 768 },
    { id: 'large', ...WIDE, width: 1024, height: 768, uiScale: 'large' },
    { id: 'phone', ...WIDE, width: 390, height: 844, touch: true },
    { id: 'landscape', ...WIDE, width: 844, height: 390, touch: true },
] as const satisfies readonly IProfile[];

export interface ICase {
    readonly id: string;
    readonly state: IState;
    readonly profile: IProfile;
    readonly locale: TLocale;
}

function select<T>(value: string, options: readonly T[], name: (option: T) => string, flag: string) {
    if (value === 'all') {
        return options;
    }
    const requested = new Set(value.split(','));
    for (const id of requested) {
        if (!options.some((option) => name(option) === id)) {
            throw new Error(`Unknown --${flag} value "${id}". Use --list to see available options.`);
        }
    }
    return options.filter((option) => requested.has(name(option)));
}

export function planReview(args: string[]) {
    const { values } = parseArgs({
        args: args[0] === '--' ? args.slice(1) : args,
        options: {
            states: { type: 'string', default: 'all' },
            profiles: { type: 'string', default: 'wide' },
            locales: { type: 'string', default: 'en' },
            out: { type: 'string' },
            compare: { type: 'string' },
            prebuilt: { type: 'boolean' },
            list: { type: 'boolean' },
            help: { type: 'boolean', short: 'h' },
        },
    });
    const states = select(values.states, STATES, (s) => s.id, 'states');
    const profiles = select(values.profiles, PROFILES, (p) => p.id, 'profiles');
    const locales = select(values.locales, LOCALE_CODES, (l) => l, 'locales');
    const cases: ICase[] = states.flatMap((state) =>
        profiles.flatMap((profile) =>
            locales.map((locale) => ({
                id: `${state.id}--${profile.id}--${locale}`,
                state,
                profile,
                locale,
            })),
        ),
    );
    return { values, cases };
}

export function describePlan() {
    return [
        'pnpm run visual:review [--states all] [--profiles wide] [--locales en]',
        'Use a comma-separated selection or all for each dimension.',
        '--out DIR       Create a fresh review folder (default .devkit/visual-review/<run>).',
        '--compare DIR   Compare requested captures with a previous review folder.',
        '--prebuilt      Use the local production build from pnpm run build.',
        '--list          Show coverage without launching the app.',
        '',
        'States',
        ...STATES.map((s) => `  ${s.id.padEnd(15)}${s.review}`),
        '',
        'Profiles',
        ...PROFILES.map(
            (p) =>
                `  ${p.id.padEnd(15)}${p.width}×${p.height} ${p.theme}, ${p.uiScale} interface${p.touch ? ', touch' : ''}${p.forcedColors ? ', forced colors' : ''}`,
        ),
        '',
        'Locales  ' + LOCALE_CODES.join(', '),
    ].join('\n');
}
