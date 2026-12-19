import { constants } from 'node:fs';
import { chmod, copyFile, mkdir, readFile, stat, writeFile } from 'node:fs/promises';
import { isAbsolute, join, relative, win32 } from 'node:path';
import { isInside, STORE, type TSandbox } from './sandbox';
import { snapshot } from './treeSnapshot';

// Only files the synthetic writer can create. New formats require a reference audit before recovery.
const storeFile = /^(?:documents\/[\w-]+\/(?:manifest\.json|drafts-[\w-]+\.json|r\d+\.pdf)|workspaces\/[\w-]+\.json)$/u;
const pathFields = new Set(['destination', 'temp', 'originalPath', 'sourceRef', 'workingCopyRef', 'keptOriginalPath']);
const factPattern = /(?:^|(?<= ))file-v2:\d+:\d+:\d+:\d+(?= |$)/gu;

async function metadataFact(path: string) {
    const { size, mtimeNs, dev, ino } = await stat(path, { bigint: true });
    return `file-v2:${size}:${mtimeNs}:${dev}:${ino}`;
}

/** Copy the complete transaction, including external stages and backups. Never open a path obtained from JSON. */
export async function cloneProfile(source: TSandbox, target: TSandbox) {
    const entries = await snapshot(source);
    // Reject any link in the destination before creating directories or opening copy targets.
    await snapshot(target);
    const facts = new Map<string, string>();
    const profiles: string[] = [];
    const unresolved = new Set<string>();
    let remappedPaths = 0;
    let remappedWitnesses = 0;
    for (const [key, entry] of entries) {
        const from = join(source.root, key);
        const to = join(target.root, key);
        if (!entry.digest) {
            await mkdir(to, { recursive: true });
            continue;
        }
        await copyFile(from, to, constants.COPYFILE_EXCL);
        if (key.startsWith('external/')) {
            facts.set(await metadataFact(from), await metadataFact(to));
        } else if (
            key === 'profile/userData/settings.json' ||
            key === 'profile/userData/recentFiles.json' ||
            (key.startsWith(`${STORE}/`) && storeFile.test(key.slice(STORE.length + 1)))
        ) {
            profiles.push(key);
        } else {
            unresolved.add(key);
        }
    }
    for (const key of profiles) {
        const file = join(target.root, key);
        const bytes = await readFile(file);
        if (!key.endsWith('.json')) {
            if (bytes.includes(Buffer.from(source.root))) {
                unresolved.add(key);
            }
            continue;
        }
        const before = remappedPaths + remappedWitnesses;
        const rewrite = (value: string, field: string) => {
            if (isAbsolute(value)) {
                if (!(isInside(source.external, value) || isInside(source.storeRoot, value)) || value.split(/[\\/]/u).includes('..')) {
                    unresolved.add(key);
                    return value;
                }
                remappedPaths++;
                return join(target.root, relative(source.root, value));
            }
            if (pathFields.has(field) || win32.isAbsolute(value) || value.includes(source.root)) {
                unresolved.add(key);
            }
            if (field !== 'witness' && field !== 'baseline') {
                return value;
            }
            return value.replace(factPattern, (fact) => {
                const mapped = facts.get(fact);
                if (mapped) {
                    remappedWitnesses++;
                }
                // A stale baseline must stay stale.
                return mapped ?? fact;
            });
        };
        const remap = (value: unknown, field = ''): unknown => {
            if (typeof value === 'string') {
                return rewrite(value, field);
            }
            if (Array.isArray(value)) {
                return value.map((item) => remap(item, field));
            }
            if (value && typeof value === 'object') {
                return Object.fromEntries(Object.entries(value).map(([name, child]) => [rewrite(name, ''), remap(child, name)]));
            }
            return value;
        };
        const output = remap(JSON.parse(bytes.toString('utf8')));
        if (before !== remappedPaths + remappedWitnesses) {
            await writeFile(file, JSON.stringify(output));
        }
    }
    for (const [key, entry] of [...entries].reverse()) {
        await chmod(join(target.root, key), entry.mode);
    }
    return { remappedPaths, remappedWitnesses, unresolved: [...unresolved] };
}
