import { existsSync } from 'node:fs';
import { join } from 'node:path';
import {
    findExternalExecutableOnPath,
    isBundledPopplerResourcePath,
    isExternalPdfOracleTool,
    resolveExternalPdfOracle,
} from './externalPdfOracle.mjs';

function platformArchTag() {
    const architecture = process.arch === 'arm64' ? 'arm64' : 'x64';
    return `${process.platform}-${architecture}`;
}

function rustTargetTag() {
    const targets: Partial<Record<NodeJS.Platform, Partial<Record<'arm64' | 'x64', string>>>> = {
        darwin: {
            arm64: 'aarch64-apple-darwin',
            x64: 'x86_64-apple-darwin',
        },
        linux: {
            arm64: 'aarch64-unknown-linux-gnu',
            x64: 'x86_64-unknown-linux-gnu',
        },
        win32: {
            arm64: 'aarch64-pc-windows-msvc',
            x64: 'x86_64-pc-windows-msvc',
        },
    };
    const architecture = process.arch === 'arm64' ? 'arm64' : 'x64';
    return targets[process.platform]?.[architecture];
}

export function resolveCliNativeToolPath(binaryName: string, crateName: string, currentDir: string, envOverride?: string) {
    if (isExternalPdfOracleTool(binaryName)) {
        return resolveExternalPdfOracle(binaryName, {
            ...(envOverride === undefined ? {} : { override: envOverride }),
            required: false,
        });
    }
    if (crateName === 'poppler') {
        const rawOverride = envOverride?.trim();
        if (rawOverride) {
            if (isBundledPopplerResourcePath(rawOverride)) {
                throw new Error(`External PDF oracle '${binaryName}' must not point into app-bundled resources: ${rawOverride}`);
            }
            return existsSync(rawOverride) ? rawOverride : null;
        }
        return findExternalExecutableOnPath(binaryName);
    }

    const executableName = process.platform === 'win32' && !binaryName.toLowerCase().endsWith('.exe') ? `${binaryName}.exe` : binaryName;
    const target = rustTargetTag();
    const candidates = [
        envOverride,
        join(currentDir, '.tmp', crateName, platformArchTag(), 'bin', executableName),
        join(currentDir, 'resources', crateName, platformArchTag(), 'bin', executableName),
        ...(target === undefined ? [] : [join(currentDir, 'native', 'target', target, 'release', executableName)]),
        join(currentDir, 'native', 'target', 'release', executableName),
    ];
    const direct = candidates.find(
        (candidate) => candidate !== undefined && !isBundledPopplerResourcePath(candidate) && existsSync(candidate),
    );
    return direct ?? findExternalExecutableOnPath(binaryName);
}
