import { existsSync } from 'fs';
import { dirname, resolve } from 'path';
import { normalizePathForLookup } from '@electron/file-access/normalizePathForLookup';
import { buildOutputPathWithSuffix } from '@electron/utils/boundedPathComponent';

interface IImageExportTarget {
    // The template and protected page/part suffix, before conflict resolution.
    targetPath: string;
    suffix: string;
    allowOverwrite: boolean;
    stagedPath?: string;
}

export interface IStagedImageFile extends IImageExportTarget {
    stagedPath: string;
}

export function resolveOutputPathConflict(file: IImageExportTarget, reservedPaths: Set<string>) {
    const { targetPath, suffix: protectedSuffix, allowOverwrite, stagedPath } = file;
    if (stagedPath !== undefined && resolve(dirname(stagedPath)) !== resolve(dirname(targetPath))) {
        throw new Error(`Image export staged output is not beside its target: ${targetPath}`);
    }
    for (let conflict = 0; ; conflict += 1) {
        const suffix = conflict ? `${protectedSuffix}-${conflict}` : protectedSuffix;
        const candidate = suffix ? buildOutputPathWithSuffix(targetPath, suffix) : targetPath;
        // Keep the identity we actually reserved. Another writer can replace
        // the path with a symlink between reservation and publication.
        const reservedKey = normalizePathForLookup(candidate);
        if (!reservedPaths.has(reservedKey) && (allowOverwrite || !existsSync(candidate))) {
            reservedPaths.add(reservedKey);
            return { targetPath: candidate, reservedKey };
        }
        if (allowOverwrite) {
            throw new Error(`Duplicate image export target: ${candidate}`);
        }
    }
}

interface IOutputPathTarget {
    path: string;
    suffix: string;
}

export function resolveSuffixedOutputPathConflicts(
    targets: IOutputPathTarget[],
    allowSingleOverwrite = true,
    reservedPaths = new Set<string>(),
) {
    return targets.map(
        ({ path, suffix }) =>
            resolveOutputPathConflict(
                {
                    targetPath: path,
                    suffix,
                    allowOverwrite: targets.length === 1 && allowSingleOverwrite,
                },
                reservedPaths,
            ).targetPath,
    );
}
