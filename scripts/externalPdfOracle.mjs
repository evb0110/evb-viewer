import { accessSync, constants, existsSync, mkdirSync, readdirSync, realpathSync, rmSync, statSync, symlinkSync } from 'node:fs';
import { delimiter, join, resolve } from 'node:path';

/**
 * @typedef {'pdftotext' | 'pdftoppm' | 'pdfimages' | 'pdfinfo'} TExternalPdfOracleTool
 */

/**
 * @typedef {object} IFindExternalExecutableOptions
 * @property {NodeJS.ProcessEnv | undefined} [env]
 * @property {NodeJS.Platform | undefined} [platform]
 */

/**
 * @typedef {object} IResolveExternalPdfOracleOptions
 * @property {NodeJS.ProcessEnv | undefined} [env]
 * @property {string | undefined} [override]
 * @property {NodeJS.Platform | undefined} [platform]
 * @property {boolean | undefined} [required]
 */

/** @type {Readonly<Record<TExternalPdfOracleTool, string>>} */
export const EXTERNAL_PDF_ORACLE_ENV_VARS = Object.freeze({
    pdftotext: 'EVB_PDFTOTEXT_PATH',
    pdftoppm: 'EVB_PDFTOPPM_PATH',
    pdfimages: 'EVB_PDFIMAGES_PATH',
    pdfinfo: 'EVB_PDFINFO_PATH',
});

/**
 * @param {string} candidatePath
 * @returns {string}
 */
function normalizePathForCheck(candidatePath) {
    return candidatePath.replace(/\\/gu, '/').toLowerCase();
}

/**
 * @param {readonly string[]} segments
 * @param {string} first
 * @param {string} second
 * @returns {boolean}
 */
function hasPathSegmentPair(segments, first, second) {
    for (let index = 0; index < segments.length - 1; index += 1) {
        if (segments[index] === first && segments[index + 1] === second) {
            return true;
        }
    }
    return false;
}

/**
 * @param {string} tool
 * @returns {tool is TExternalPdfOracleTool}
 */
export function isExternalPdfOracleTool(tool) {
    if (typeof tool !== 'string') {
        return false;
    }
    const normalized = tool.replace(/\.exe$/iu, '').toLowerCase();
    return Object.prototype.hasOwnProperty.call(EXTERNAL_PDF_ORACLE_ENV_VARS, normalized);
}

/**
 * @param {string} candidatePath
 * @returns {boolean}
 */
export function isBundledPopplerResourcePath(candidatePath) {
    const normalized = normalizePathForCheck(candidatePath);
    const segments = normalized.split('/');
    return (
        hasPathSegmentPair(segments, 'resources', 'poppler') ||
        hasPathSegmentPair(segments, 'macos', 'native-tools') ||
        normalized.includes('.app/contents/') ||
        normalized.includes('/contents/macos/native-tools') ||
        normalized.includes('/app.asar')
    );
}

/**
 * @param {string} candidatePath
 * @returns {boolean}
 */
function resolvesIntoBundledPopplerResourcePath(candidatePath) {
    if (isBundledPopplerResourcePath(candidatePath)) {
        return true;
    }
    try {
        return isBundledPopplerResourcePath(realpathSync(candidatePath));
    } catch {
        return false;
    }
}

/**
 * @param {NodeJS.Platform} platform
 * @returns {string}
 */
function getPathDelimiter(platform) {
    return platform === 'win32' ? ';' : platform === process.platform ? delimiter : ':';
}

/**
 * @param {NodeJS.ProcessEnv} env
 * @param {NodeJS.Platform} platform
 * @returns {string}
 */
function getPathEnvKey(env, platform) {
    if (platform === 'win32') {
        const match = Object.keys(env).find((key) => key.toLowerCase() === 'path');
        if (match !== undefined) {
            return match;
        }
    }
    return 'PATH';
}

/**
 * @param {string} candidatePath
 * @param {NodeJS.Platform} platform
 * @returns {boolean}
 */
function isExecutableFile(candidatePath, platform) {
    try {
        if (!statSync(candidatePath).isFile()) {
            return false;
        }
        if (platform !== 'win32') {
            accessSync(candidatePath, constants.X_OK);
        }
        return true;
    } catch {
        return false;
    }
}

/**
 * @param {string} tool
 * @param {NodeJS.Platform} platform
 * @returns {string[]}
 */
function executableCandidatesForTool(tool, platform) {
    if (platform === 'win32') {
        return tool.toLowerCase().endsWith('.exe') ? [tool] : [`${tool}.exe`, tool];
    }
    return [tool];
}

/**
 * @param {string} tool
 * @param {IFindExternalExecutableOptions} [options]
 * @returns {string | null}
 */
export function findExternalExecutableOnPath(tool, options = {}) {
    const env = options.env ?? process.env;
    const platform = options.platform ?? process.platform;
    const pathValue = env[getPathEnvKey(env, platform)];
    if (!pathValue) {
        return null;
    }
    const candidates = executableCandidatesForTool(tool, platform);
    for (const rawDir of pathValue.split(getPathDelimiter(platform))) {
        const dir = rawDir.trim().replace(/^"(.*)"$/u, '$1');
        if (!dir || resolvesIntoBundledPopplerResourcePath(dir)) {
            continue;
        }
        for (const filename of candidates) {
            const candidate = resolve(dir, filename);
            if (!resolvesIntoBundledPopplerResourcePath(candidate) && isExecutableFile(candidate, platform)) {
                return candidate;
            }
        }
    }
    return null;
}

/**
 * Resolves an external Poppler binary strictly for test/dev oracle checks.
 * Reads an explicit override or `EVB_PDFTOTEXT_PATH`, `EVB_PDFTOPPM_PATH`,
 * `EVB_PDFIMAGES_PATH`, or `EVB_PDFINFO_PATH`, then system `PATH`.
 * Always rejects paths inside app-bundled resources (`resources/poppler`,
 * `Contents/MacOS/native-tools`, `.app/Contents/`, `app.asar`), and throws a
 * clear error naming the env var when absent (unless `required: false`).
 *
 * @param {TExternalPdfOracleTool} tool
 * @param {IResolveExternalPdfOracleOptions} [options]
 * @returns {string | null}
 */
export function resolveExternalPdfOracle(tool, options = {}) {
    const normalizedTool = tool.replace(/\.exe$/iu, '').toLowerCase();
    if (!isExternalPdfOracleTool(normalizedTool)) {
        throw new Error(`Unsupported external PDF oracle tool '${String(tool)}'.`);
    }
    const envVar = EXTERNAL_PDF_ORACLE_ENV_VARS[normalizedTool];
    const env = options.env ?? process.env;
    const platform = options.platform ?? process.platform;
    const required = options.required ?? true;
    const rawOverride = (options.override ?? env[envVar])?.trim();

    if (rawOverride) {
        const isBareName = !rawOverride.includes('/') && !rawOverride.includes('\\');
        if (isBareName) {
            const resolvedFromPath = findExternalExecutableOnPath(rawOverride, { env, platform });
            if (resolvedFromPath !== null) {
                return resolvedFromPath;
            }
            if (!required) {
                return null;
            }
            throw new Error(
                `External PDF oracle '${normalizedTool}' configured via ${envVar}="${rawOverride}" was not found on PATH. Set ${envVar} to an absolute external ${normalizedTool} path or install Poppler on PATH.`,
            );
        }
        const resolvedOverride = resolve(rawOverride);
        if (isBundledPopplerResourcePath(rawOverride) || resolvesIntoBundledPopplerResourcePath(resolvedOverride)) {
            throw new Error(
                `External PDF oracle '${normalizedTool}' configured via ${envVar}="${resolvedOverride}" must not point into app-bundled resources. Set ${envVar} to an external system ${normalizedTool} binary or unset ${envVar} to use PATH.`,
            );
        }
        if (!isExecutableFile(resolvedOverride, platform)) {
            if (!required) {
                return null;
            }
            throw new Error(
                `External PDF oracle '${normalizedTool}' configured via ${envVar}="${resolvedOverride}" does not exist or is not executable. Set ${envVar} to a valid external ${normalizedTool} binary.`,
            );
        }
        return resolvedOverride;
    }

    const fromPath = findExternalExecutableOnPath(normalizedTool, { env, platform });
    if (fromPath !== null) {
        return fromPath;
    }

    if (!required) {
        return null;
    }

    throw new Error(
        `External PDF oracle '${normalizedTool}' is not available on PATH. Install Poppler on PATH or set ${envVar} to the external ${normalizedTool} executable path (app-bundled Poppler resources are never used).`,
    );
}

const POPPLER_BINARY_BASENAMES = /** @type {const} */ (['pdftotext', 'pdftoppm', 'pdfimages', 'pdfinfo', 'pdftocairo']);
const CORE_POSIX_UTILITIES = /** @type {const} */ (['sh', 'ps']);

/**
 * @typedef {object} ICreateProductEnvWithoutPopplerOracleOptions
 * @property {NodeJS.Platform | undefined} [platform]
 * @property {string | undefined} [shadowDirRoot]
 * @property {readonly string[] | undefined} [extraBlockedTools]
 */

/**
 * @param {string} directory
 * @param {readonly string[]} blockedTools
 * @param {NodeJS.Platform} platform
 * @returns {boolean}
 */
function directoryContainsBlockedBinary(directory, blockedTools, platform) {
    for (const tool of blockedTools) {
        for (const filename of executableCandidatesForTool(tool, platform)) {
            if (existsSync(join(directory, filename))) {
                return true;
            }
        }
    }
    return false;
}

/**
 * @param {string} directory
 * @param {NodeJS.Platform} platform
 * @returns {boolean}
 */
function directoryContainsCoreUtilities(directory, platform) {
    if (platform === 'win32') {
        return existsSync(join(directory, 'cmd.exe'));
    }
    return CORE_POSIX_UTILITIES.some((tool) => existsSync(join(directory, tool)));
}

/**
 * @param {string} sourceDir
 * @param {string} shadowRoot
 * @param {number} index
 * @param {readonly string[]} blockedTools
 * @param {NodeJS.Platform} platform
 * @returns {string}
 */
function createFilteredPopplerFreeBinDirectory(sourceDir, shadowRoot, index, blockedTools, platform) {
    const filteredDir = join(shadowRoot, 'isolated-product-path', `bin-${String(index)}`);
    rmSync(filteredDir, { recursive: true, force: true });
    mkdirSync(filteredDir, { recursive: true });
    const blocked = new Set(
        blockedTools.flatMap((tool) => executableCandidatesForTool(tool, platform).map((candidate) => candidate.toLowerCase())),
    );
    for (const entry of readdirSync(sourceDir)) {
        if (blocked.has(entry.toLowerCase())) {
            continue;
        }
        try {
            symlinkSync(join(sourceDir, entry), join(filteredDir, entry));
        } catch {
            // Skip unreadable or racing entries inside shared system directories.
        }
    }
    return filteredDir;
}

/**
 * Produces a child-process environment for launched product processes where
 * driver-side Poppler oracle overrides and Poppler `PATH` entries are absent.
 *
 * @param {NodeJS.ProcessEnv} [env]
 * @param {ICreateProductEnvWithoutPopplerOracleOptions} [options]
 * @returns {NodeJS.ProcessEnv}
 */
export function createProductEnvWithoutPopplerOracle(env = process.env, options = {}) {
    const platform = options.platform ?? process.platform;
    const pathDelimiter = getPathDelimiter(platform);
    const pathKey = getPathEnvKey(env, platform);
    const nextEnv = { ...env };
    const blockedTools = [...POPPLER_BINARY_BASENAMES, ...(options.extraBlockedTools ?? [])];

    // Explicitly assign undefined so spreading `{...process.env, ...nextEnv}`
    // clears any driver-owned oracle overrides from the child environment.
    for (const envVar of Object.values(EXTERNAL_PDF_ORACLE_ENV_VARS)) {
        nextEnv[envVar] = undefined;
    }

    const rawPath = env[pathKey];
    if (typeof rawPath === 'string') {
        /** @type {string[]} */
        const filteredEntries = [];
        let shadowIndex = 0;
        for (const rawEntry of rawPath.split(pathDelimiter)) {
            const entry = rawEntry.trim().replace(/^"(.*)"$/u, '$1');
            if (!entry || isBundledPopplerResourcePath(entry)) {
                continue;
            }
            if (!directoryContainsBlockedBinary(entry, blockedTools, platform)) {
                filteredEntries.push(entry);
                continue;
            }
            if (directoryContainsCoreUtilities(entry, platform) && options.shadowDirRoot && platform !== 'win32') {
                filteredEntries.push(
                    createFilteredPopplerFreeBinDirectory(entry, options.shadowDirRoot, shadowIndex, blockedTools, platform),
                );
                shadowIndex += 1;
            }
        }
        nextEnv[pathKey] = filteredEntries.join(pathDelimiter);
    }

    return nextEnv;
}
