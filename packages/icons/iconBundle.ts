import { readFileSync, readdirSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { getIconData, getIcons, iconToSVG, parseSVGContent } from '@iconify/utils';
import * as v from 'valibot';
import type { IBundledIcon } from './types';

type TIconifyCollection = Parameters<typeof getIcons>[0];

/** A directory of `<name>.svg` files served under `<prefix>:<name>`. */
export interface ICustomIconCollection {
    readonly prefix: string;
    readonly dir: string;
}

export interface IIconBundleOptions {
    /** Iconify names (`ph:x`) resolved from `@iconify-json/<prefix>` packages. */
    readonly icons: readonly string[];
    readonly customCollections?: readonly ICustomIconCollection[];
}

const ICON_TRANSFORM_ENTRIES = {
    left: v.exactOptional(v.number()),
    top: v.exactOptional(v.number()),
    width: v.exactOptional(v.number()),
    height: v.exactOptional(v.number()),
    rotate: v.exactOptional(v.number()),
    hFlip: v.exactOptional(v.boolean()),
    vFlip: v.exactOptional(v.boolean()),
};
const ICONIFY_COLLECTION_SCHEMA = v.object({
    prefix: v.string(),
    icons: v.record(v.string(), v.object({ body: v.string(), ...ICON_TRANSFORM_ENTRIES })),
    aliases: v.exactOptional(v.record(v.string(), v.object({ parent: v.string(), ...ICON_TRANSFORM_ENTRIES }))),
    left: v.exactOptional(v.number()),
    top: v.exactOptional(v.number()),
    width: v.exactOptional(v.number()),
    height: v.exactOptional(v.number()),
});

const SVG_ROOT_ATTRIBUTES_KEPT_ON_RENDER = new Set(['fill', 'stroke', 'stroke-width', 'stroke-linecap', 'stroke-linejoin']);
const SVG_ID_DEFINITION_PATTERN = /\sid=(["'])([^\s"']+)\1/gu;
const REGEX_META_PATTERN = /[.*+?^${}()|[\]\\]/gu;
const NON_ID_CHAR_PATTERN = /[^a-zA-Z0-9-]/gu;

function buildIconIdPrefix(iconKey: string) {
    const { prefix, name } = splitIconName(iconKey);
    const safePrefix = prefix.replace(NON_ID_CHAR_PATTERN, '_');
    const safeName = name.replace(NON_ID_CHAR_PATTERN, '_');
    return `evb-icon_${safePrefix}_${safeName}`;
}

/**
 * Rewrites internal SVG `id` definitions and references (`url(#id)`,
 * `href="#id"`, SMIL events) at build time with a deterministic prefix unique
 * to `iconKey`. Icons with internal IDs (such as flags) then render without
 * runtime ID rewriting or cross-icon collisions on the same page.
 */
export function prefixSvgIds(body: string, iconKey: string): string {
    const ids: string[] = [];
    const seen = new Set<string>();
    for (const match of body.matchAll(SVG_ID_DEFINITION_PATTERN)) {
        const id = match[2];
        if (id && !seen.has(id)) {
            seen.add(id);
            ids.push(id);
        }
    }
    if (ids.length === 0) {
        return body;
    }

    const prefix = buildIconIdPrefix(iconKey);
    const idMap = new Map<string, string>();
    for (const [index, id] of ids.entries()) {
        idMap.set(id, `${prefix}_${index}`);
    }

    const escaped = ids.toSorted((a, b) => b.length - a.length).map((id) => id.replace(REGEX_META_PATTERN, '\\$&'));
    const idGroup = `(${escaped.join('|')})`;
    const refPattern = new RegExp(
        `(\\bid=["'])${idGroup}(?=["'])|(url\\(#)${idGroup}(?=\\))|(\\b(?:xlink:)?href=["']#)${idGroup}(?=["'])|([;"'])${idGroup}(?=\\.[a-z])`,
        'gu',
    );
    return body.replace(
        refPattern,
        (
            full,
            defPrefix: string | undefined,
            defId: string | undefined,
            urlPrefix: string | undefined,
            urlId: string | undefined,
            hrefPrefix: string | undefined,
            hrefId: string | undefined,
            smilPrefix: string | undefined,
            smilId: string | undefined,
        ) => {
            const prefixToken = defPrefix ?? urlPrefix ?? hrefPrefix ?? smilPrefix;
            const matchedId = defId ?? urlId ?? hrefId ?? smilId;
            const next = matchedId ? idMap.get(matchedId) : undefined;
            return prefixToken && next ? `${prefixToken}${next}` : full;
        },
    );
}

function splitIconName(iconName: string) {
    const segments = iconName.split(':');
    const [prefix, name] = segments;
    if (segments.length !== 2 || !prefix || !name) {
        throw new Error(`Invalid bundled icon name: ${iconName}`);
    }
    return { prefix, name };
}

function readIconifyCollection(rootDir: string, prefix: string): TIconifyCollection {
    const requireFromRoot = createRequire(path.join(rootDir, 'package.json'));
    const source: unknown = requireFromRoot(`@iconify-json/${prefix}/icons.json`);
    const parsed = v.safeParse(ICONIFY_COLLECTION_SCHEMA, source);
    if (!parsed.success) {
        throw new Error(`Unreadable icon collection: @iconify-json/${prefix}`);
    }
    return parsed.output;
}

function readCustomCollection(rootDir: string, collection: ICustomIconCollection) {
    const directory = path.resolve(rootDir, collection.dir);
    const icons = new Map<string, IBundledIcon>();
    for (const fileName of readdirSync(directory)
        .filter((entry) => entry.endsWith('.svg'))
        .sort()) {
        const parsed = parseSVGContent(readFileSync(path.join(directory, fileName), 'utf8'));
        const viewBox = parsed?.attribs.viewBox;
        if (!parsed || !viewBox) {
            throw new Error(`Custom icon needs a viewBox: ${collection.dir}/${fileName}`);
        }
        const attributes: Record<string, string> = {};
        for (const [name, value] of Object.entries(parsed.attribs)) {
            if (SVG_ROOT_ATTRIBUTES_KEPT_ON_RENDER.has(name)) {
                attributes[name] = value;
            }
        }
        const iconKey = `${collection.prefix}:${fileName.slice(0, -'.svg'.length)}`;
        icons.set(iconKey, {
            body: prefixSvgIds(parsed.body.trim(), iconKey),
            viewBox,
            attributes,
        });
    }
    return icons;
}

/**
 * Validate every bundled icon against its Iconify JSON collection at build
 * time and emit only those icons. The bundle is the whole icon source: no
 * icon is fetched at runtime (CSP connect-src blocks api.iconify.design).
 */
export function buildIconBundle(rootDir: string, options: IIconBundleOptions): Record<string, IBundledIcon> {
    const namesByPrefix = new Map<string, string[]>();
    for (const iconName of options.icons) {
        const { prefix, name } = splitIconName(iconName);
        namesByPrefix.set(prefix, [...(namesByPrefix.get(prefix) ?? []), name]);
    }

    const bundle: Record<string, IBundledIcon> = {};
    for (const [prefix, names] of namesByPrefix) {
        const collection = readIconifyCollection(rootDir, prefix);
        const subset = getIcons(collection, names, true);
        if (!subset) {
            throw new Error(`Unreadable icon collection: @iconify-json/${prefix}`);
        }
        const missing = subset.not_found ?? [];
        if (missing.length > 0) {
            throw new Error(`Icons missing from @iconify-json/${prefix}: ${missing.join(', ')}`);
        }
        for (const name of names) {
            const data = getIconData(subset, name);
            if (!data) {
                throw new Error(`Icons missing from @iconify-json/${prefix}: ${name}`);
            }
            const iconKey = `${prefix}:${name}`;
            const svg = iconToSVG(data);
            bundle[iconKey] = {
                body: prefixSvgIds(svg.body, iconKey),
                viewBox: svg.attributes.viewBox,
                attributes: {},
            };
        }
    }

    for (const collection of options.customCollections ?? []) {
        for (const [name, icon] of readCustomCollection(rootDir, collection)) {
            bundle[name] = icon;
        }
    }
    return bundle;
}
