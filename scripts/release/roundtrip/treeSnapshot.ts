import { lstat, readdir, readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { isDeepStrictEqual } from 'node:util';
import { digestOf } from './payloads';
import type { TSandbox } from './sandbox';

interface IEntry {
    readonly mode: number;
    readonly digest?: string;
    readonly size?: number;
}
export type TSnapshot = ReadonlyMap<string, IEntry>;

/** Fixtures are small. Refuse links and special files before reading any of their contents. */
export async function snapshot(sandbox: TSandbox): Promise<TSnapshot> {
    const entries = new Map<string, IEntry>();
    async function visit(key: string) {
        const path = join(sandbox.root, key);
        const stat = await lstat(path);
        const mode = stat.mode & 0o777;
        if (stat.isDirectory()) {
            entries.set(key, { mode });
            for (const name of (await readdir(path)).sort()) {
                await visit(`${key}/${name}`);
            }
        } else if (stat.isFile() && stat.nlink === 1) {
            entries.set(key, { mode, size: stat.size, digest: digestOf(await readFile(path)) });
        } else {
            throw new Error(`Unsafe link or special file at ${key}`);
        }
    }
    if (!(await lstat(sandbox.root)).isDirectory()) {
        throw new Error('Sandbox root replaced');
    }
    await visit('profile');
    await visit('external');
    return entries;
}

export function diffSnapshots(before: TSnapshot, after: TSnapshot) {
    const keys = new Set([...before.keys(), ...after.keys()]);
    return [...keys]
        .filter((path) => !isDeepStrictEqual(before.get(path), after.get(path)))
        .map((path) => ({
            path,
            before: before.get(path),
            after: after.get(path),
        }));
}
export type TMutation = ReturnType<typeof diffSnapshots>[number];
