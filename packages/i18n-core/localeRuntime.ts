import {
    formatTranslationLeaf,
    getNestedTranslationLeaf,
    normalizeTranslationParams,
    type TMessageParams,
    type TTranslationLeaf,
} from '@i18n-core/messageFormat';

export interface IValueCell<TValue> {
    value: TValue;
}

export type TLocaleMessages = Readonly<Record<string, unknown>>;

export interface ILocaleRuntimeOptions<TLocale extends string> {
    defaultLocale: TLocale;
    defaultMessages: TLocaleMessages;
    resolveLocale: (value: unknown) => TLocale;
    loadMessages: (locale: TLocale) => Promise<TLocaleMessages>;
    // The runtime stays framework-neutral: Vue callers pass `shallowRef`, so
    // anything that reads `locale` or calls `translate` re-renders on a switch.
    createCell: <TValue>(value: TValue) => IValueCell<TValue>;
}

export interface ILocaleRuntime<TLocale extends string> {
    readonly locale: { readonly value: TLocale };
    getLocaleMessage: (locale: TLocale) => TLocaleMessages;
    setLocaleMessage: (locale: TLocale, messages: TLocaleMessages) => void;
    loadLocaleMessages: (locale: string) => Promise<void>;
    setLocale: (locale: string) => Promise<void>;
    translate: (key: string, params?: TMessageParams | number) => string;
}

interface ITranslationLeafCache {
    primaryMessages: TLocaleMessages;
    fallbackMessages: TLocaleMessages;
    leaves: Map<string, TTranslationLeaf>;
}

const EMPTY_MESSAGES: TLocaleMessages = Object.freeze({});

export function createLocaleRuntime<TLocale extends string>(options: ILocaleRuntimeOptions<TLocale>): ILocaleRuntime<TLocale> {
    const { defaultLocale, resolveLocale } = options;
    const locale = options.createCell(defaultLocale);
    // Replaced, never mutated, so a shallow reactive cell notices each load.
    const loadedMessages = options.createCell<ReadonlyMap<TLocale, TLocaleMessages>>(new Map([[defaultLocale, options.defaultMessages]]));
    const pendingLoads = new Map<TLocale, Promise<void>>();
    // Resolving a dotted key walks two message trees; the result only changes when
    // a locale's message objects are replaced, so cache per locale by tree identity.
    const leafCacheByLocale = new Map<TLocale, ITranslationLeafCache>();
    let latestLocaleRequest = 0;

    function getLocaleMessage(target: TLocale) {
        return loadedMessages.value.get(target) ?? EMPTY_MESSAGES;
    }

    function setLocaleMessage(target: TLocale, messages: TLocaleMessages) {
        loadedMessages.value = new Map(loadedMessages.value).set(target, messages);
    }

    function loadLocaleMessages(rawLocale: string) {
        const target = resolveLocale(rawLocale);
        if (loadedMessages.value.has(target)) {
            return Promise.resolve();
        }
        const pending = pendingLoads.get(target);
        if (pending) {
            return pending;
        }
        const load = options
            .loadMessages(target)
            .then((messages) => {
                setLocaleMessage(target, messages);
            })
            .finally(() => {
                pendingLoads.delete(target);
            });
        pendingLoads.set(target, load);
        return load;
    }

    // The most recent request wins, so a slow message chunk for an earlier
    // choice cannot switch the locale back after a later one applied.
    async function setLocale(rawLocale: string) {
        const target = resolveLocale(rawLocale);
        const request = ++latestLocaleRequest;
        await loadLocaleMessages(target);
        if (request === latestLocaleRequest) {
            locale.value = target;
        }
    }

    function resolveLeaf(current: TLocale, key: string): TTranslationLeaf {
        const primaryMessages = getLocaleMessage(current);
        const fallbackMessages = getLocaleMessage(defaultLocale);
        const cached = leafCacheByLocale.get(current);
        const cache =
            cached?.primaryMessages === primaryMessages && cached.fallbackMessages === fallbackMessages
                ? cached
                : { primaryMessages, fallbackMessages, leaves: new Map<string, TTranslationLeaf>() };
        if (cache !== cached) {
            leafCacheByLocale.set(current, cache);
        }
        const cachedLeaf = cache.leaves.get(key);
        if (cachedLeaf !== undefined) {
            return cachedLeaf;
        }
        const leaf = getNestedTranslationLeaf(primaryMessages, key) ?? getNestedTranslationLeaf(fallbackMessages, key) ?? key;
        cache.leaves.set(key, leaf);
        return leaf;
    }

    function translate(key: string, params?: TMessageParams | number) {
        const current = locale.value;
        return formatTranslationLeaf(resolveLeaf(current, key), normalizeTranslationParams(params), current);
    }

    return {
        locale,
        getLocaleMessage,
        setLocaleMessage,
        loadLocaleMessages,
        setLocale,
        translate,
    };
}

// A placeholder keeps its `{name}` source text as the fallback when no slot fills it.
export type TMessageTemplatePart = { kind: 'text'; text: string } | { kind: 'placeholder'; name: string; text: string };

// Splits a translated template around its `{name}` placeholders so a component
// can render markup (links, counters) in their place.
export function splitMessageTemplate(template: string): TMessageTemplatePart[] {
    const parts: TMessageTemplatePart[] = [];
    let cursor = 0;
    for (const match of template.matchAll(/\{(\w+)\}/g)) {
        if (match.index > cursor) {
            parts.push({ kind: 'text', text: template.slice(cursor, match.index) });
        }
        parts.push({ kind: 'placeholder', name: match[1] ?? '', text: match[0] });
        cursor = match.index + match[0].length;
    }
    if (cursor < template.length) {
        parts.push({ kind: 'text', text: template.slice(cursor) });
    }
    return parts;
}
