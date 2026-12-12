import { realpath, stat } from 'node:fs/promises';
import type { BigIntStats } from 'node:fs';
import { decodeJson, encodeJson, isRecord, STORE_ID_PATTERN } from '@document-store/documentDirectory';
import { getDocumentStore, type IOpenDocument } from '@electron/file-access/documentStore';
import { normalizePathForLookup } from '@electron/file-access/normalizePathForLookup';

const SIGNED_ORIGINALS_DIR = 'signed-originals';

export interface IProtectedSignedOriginalIdentity {
    readonly rawPath: string;
    readonly lookupPath: string;
    readonly realPath: string | null;
    readonly dev: bigint | null;
    readonly ino: bigint | null;
}

interface IPersistedProtectedSignedOriginal {
    readonly version: 1;
    readonly rawPath: string;
    readonly lookupPath: string;
    readonly realPath: string | null;
    readonly dev: string | null;
    readonly ino: string | null;
}

const protectedSignedOriginals = new WeakMap<IOpenDocument, IProtectedSignedOriginalIdentity>();

function signedOriginalRecordPath(directoryId: string): string | null {
    return STORE_ID_PATTERN.test(directoryId) ? `${SIGNED_ORIGINALS_DIR}/${directoryId}.json` : null;
}

function parseOptionalBigInt(value: unknown): bigint | null {
    return typeof value === 'string' && /^\d+$/u.test(value) ? BigInt(value) : null;
}

function serializeProtectedSignedOriginal(identity: IProtectedSignedOriginalIdentity): IPersistedProtectedSignedOriginal {
    return {
        version: 1,
        rawPath: identity.rawPath,
        lookupPath: identity.lookupPath,
        realPath: identity.realPath,
        dev: identity.dev === null ? null : identity.dev.toString(),
        ino: identity.ino === null ? null : identity.ino.toString(),
    };
}

function decodeProtectedSignedOriginal(value: unknown): IProtectedSignedOriginalIdentity | null {
    if (
        !isRecord(value) ||
        value.version !== 1 ||
        typeof value.rawPath !== 'string' ||
        value.rawPath.length === 0 ||
        typeof value.lookupPath !== 'string' ||
        (value.realPath !== null && typeof value.realPath !== 'string') ||
        (value.dev !== null && typeof value.dev !== 'string') ||
        (value.ino !== null && typeof value.ino !== 'string')
    ) {
        return null;
    }
    return {
        rawPath: value.rawPath,
        lookupPath: value.lookupPath,
        realPath: value.realPath,
        dev: parseOptionalBigInt(value.dev),
        ino: parseOptionalBigInt(value.ino),
    };
}

async function persistProtectedSignedOriginal(directoryId: string, identity: IProtectedSignedOriginalIdentity): Promise<void> {
    const path = signedOriginalRecordPath(directoryId);
    if (!path) {
        return;
    }
    await getDocumentStore().port.writeAtomic(path, encodeJson(serializeProtectedSignedOriginal(identity)));
}

export async function readPersistedProtectedSignedOriginal(directoryId: string): Promise<IProtectedSignedOriginalIdentity | null> {
    const path = signedOriginalRecordPath(directoryId);
    if (!path) {
        return null;
    }
    try {
        return decodeProtectedSignedOriginal(decodeJson(await getDocumentStore().port.read(path)));
    } catch {
        return null;
    }
}

export async function captureProtectedSignedOriginalIdentity(
    sourcePath: string,
    admission?: BigIntStats,
): Promise<IProtectedSignedOriginalIdentity> {
    const lookupPath = normalizePathForLookup(sourcePath);
    const realPath = await realpath(sourcePath).catch(() => null);
    const stats = await stat(sourcePath, { bigint: true }).catch(() => admission ?? null);
    const hasInode = stats !== null && stats.ino !== 0n;
    return {
        rawPath: sourcePath,
        lookupPath,
        realPath,
        dev: hasInode ? stats.dev : null,
        ino: hasInode ? stats.ino : null,
    };
}

export async function isSameProtectedSignedOriginalPath(
    targetPath: string,
    protectedOriginal: IProtectedSignedOriginalIdentity,
): Promise<boolean> {
    const targetLookup = normalizePathForLookup(targetPath);
    if (targetLookup.length > 0 && protectedOriginal.lookupPath.length > 0 && targetLookup === protectedOriginal.lookupPath) {
        return true;
    }
    const targetRealPath = await realpath(targetPath).catch(() => null);
    if (targetRealPath !== null) {
        if (protectedOriginal.realPath !== null && targetRealPath === protectedOriginal.realPath) {
            return true;
        }
        const targetRealLookup = normalizePathForLookup(targetRealPath);
        if (targetRealLookup.length > 0 && protectedOriginal.lookupPath.length > 0 && targetRealLookup === protectedOriginal.lookupPath) {
            return true;
        }
        const currentOriginalRealPath = await realpath(protectedOriginal.rawPath).catch(() => null);
        if (currentOriginalRealPath !== null && targetRealPath === currentOriginalRealPath) {
            return true;
        }
    }
    const targetStats = await stat(targetPath, { bigint: true }).catch(() => null);
    if (targetStats !== null && targetStats.ino !== 0n) {
        if (protectedOriginal.dev !== null && protectedOriginal.ino !== null) {
            if (targetStats.dev === protectedOriginal.dev && targetStats.ino === protectedOriginal.ino) {
                return true;
            }
        }
        const currentOriginalStats = await stat(protectedOriginal.rawPath, { bigint: true }).catch(() => null);
        if (
            currentOriginalStats !== null &&
            currentOriginalStats.ino !== 0n &&
            targetStats.dev === currentOriginalStats.dev &&
            targetStats.ino === currentOriginalStats.ino
        ) {
            return true;
        }
    }
    return false;
}

export async function protectSignedOriginal(entry: IOpenDocument, sourcePath: string, admission?: BigIntStats): Promise<void> {
    const identity = await captureProtectedSignedOriginalIdentity(sourcePath, admission);
    protectedSignedOriginals.set(entry, identity);
    await persistProtectedSignedOriginal(entry.doc.id, identity);
}

export async function restoreProtectedSignedOriginal(entry: IOpenDocument, fallbackOriginalPath?: string | null): Promise<boolean> {
    const persisted = await readPersistedProtectedSignedOriginal(entry.doc.id);
    if (persisted !== null) {
        protectedSignedOriginals.set(entry, persisted);
        return true;
    }
    if (fallbackOriginalPath) {
        await protectSignedOriginal(entry, fallbackOriginalPath, entry.admission).catch(() => undefined);
        if (!protectedSignedOriginals.has(entry)) {
            protectedSignedOriginals.set(entry, await captureProtectedSignedOriginalIdentity(fallbackOriginalPath, entry.admission));
        }
        return true;
    }
    return false;
}

export function getProtectedSignedOriginal(entry: IOpenDocument): IProtectedSignedOriginalIdentity | null {
    return protectedSignedOriginals.get(entry) ?? null;
}

export async function clearProtectedSignedOriginal(entry: IOpenDocument): Promise<void> {
    protectedSignedOriginals.delete(entry);
    const path = signedOriginalRecordPath(entry.doc.id);
    if (path) {
        await getDocumentStore()
            .port.remove(path)
            .catch(() => undefined);
    }
}

export async function inheritProtectedSignedOriginal(source: IOpenDocument, fork: IOpenDocument): Promise<void> {
    const protectedOriginal = protectedSignedOriginals.get(source) ?? (await readPersistedProtectedSignedOriginal(source.doc.id));
    if (protectedOriginal) {
        protectedSignedOriginals.set(fork, protectedOriginal);
        await persistProtectedSignedOriginal(fork.doc.id, protectedOriginal).catch(() => undefined);
    }
}
