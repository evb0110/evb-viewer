import { app, net, protocol } from 'electron';
import { readdir } from 'node:fs/promises';
import { basename, dirname, extname, isAbsolute, join, normalize, relative } from 'node:path';
import { pathToFileURL } from 'node:url';
import { isErrnoException } from '@contracts/runtimeGuards';
import { config } from '@electron/config';
import { resolveProductionContentSecurityPolicy } from '@electron/security/csp';

const APP_PROTOCOL_SCHEME = 'evb-viewer';
const APP_PROTOCOL_HOST = 'app';

const MIME_TYPES = new Map([
    ['.css', 'text/css; charset=utf-8'],
    ['.html', 'text/html; charset=utf-8'],
    ['.ico', 'image/x-icon'],
    ['.js', 'text/javascript; charset=utf-8'],
    ['.json', 'application/json; charset=utf-8'],
    ['.mjs', 'text/javascript; charset=utf-8'],
    ['.png', 'image/png'],
    ['.svg', 'image/svg+xml; charset=utf-8'],
    ['.wasm', 'application/wasm'],
    ['.woff', 'font/woff'],
    ['.woff2', 'font/woff2'],
]);

type TStaticEntryKind = 'file' | 'directory';
type TDirectoryReadResult = { status: 'ok'; entries: ReadonlyMap<string, TStaticEntryKind> } | { status: 'missing' } | { status: 'error' };
type TStaticEntryKindResult = { status: 'ok'; kind: TStaticEntryKind | null } | { status: 'error' };
interface IStaticPathResolutionResult {
    resolvedPath: string | null;
    cacheable: boolean;
}

let isSchemeRegistered = false;
let isHandlerRegistered = false;
const packagedPathResolutionCache = new Map<string, string | null>();
const inFlightPathResolutions = new Map<string, Promise<string | null>>();
const PACKAGED_PATH_RESOLUTION_CACHE_MAX_ENTRIES = 4_096;
const packagedDirectoryEntryCache = new Map<string, ReadonlyMap<string, TStaticEntryKind> | null>();
const inFlightDirectoryReads = new Map<string, Promise<TDirectoryReadResult>>();
const PACKAGED_DIRECTORY_ENTRY_CACHE_MAX_ENTRIES = 256;

export function registerAppProtocolScheme() {
    if (isSchemeRegistered) {
        return;
    }
    isSchemeRegistered = true;
    protocol.registerSchemesAsPrivileged([
        {
            scheme: APP_PROTOCOL_SCHEME,
            privileges: {
                bypassCSP: false,
                corsEnabled: true,
                secure: true,
                standard: true,
                supportFetchAPI: true,
                codeCache: true,
            },
        },
    ]);
}

function createResponse(body: BodyInit | null, init: ResponseInit = {}) {
    return new Response(body, init);
}

function isPackagedDirectoryCacheEnabled() {
    return !config.isDev && app.isPackaged;
}

async function resolveStaticFilePath(url: URL): Promise<string | null> {
    const cacheKey = `${url.hostname}\0${url.pathname}`;
    if (packagedPathResolutionCache.has(cacheKey)) {
        const cachedPath = packagedPathResolutionCache.get(cacheKey) ?? null;
        packagedPathResolutionCache.delete(cacheKey);
        packagedPathResolutionCache.set(cacheKey, cachedPath);
        return cachedPath;
    }

    const existing = inFlightPathResolutions.get(cacheKey);
    if (existing) {
        return existing;
    }

    const resolution = resolveUncachedStaticFilePath(url)
        .then(({ resolvedPath, cacheable }) => {
            if (cacheable) {
                const oldestKey = packagedPathResolutionCache.keys().next().value;
                if (oldestKey !== undefined && packagedPathResolutionCache.size >= PACKAGED_PATH_RESOLUTION_CACHE_MAX_ENTRIES) {
                    packagedPathResolutionCache.delete(oldestKey);
                }
                packagedPathResolutionCache.set(cacheKey, resolvedPath);
            }
            return resolvedPath;
        })
        .finally(() => {
            inFlightPathResolutions.delete(cacheKey);
        });
    inFlightPathResolutions.set(cacheKey, resolution);
    return resolution;
}

async function readUncachedDirectoryEntryKinds(directoryPath: string): Promise<TDirectoryReadResult> {
    try {
        const entries = new Map<string, TStaticEntryKind>();
        for (const candidate of await readdir(directoryPath, { withFileTypes: true })) {
            if (candidate.isFile()) {
                entries.set(candidate.name, 'file');
            } else if (candidate.isDirectory()) {
                entries.set(candidate.name, 'directory');
            }
        }
        return { status: 'ok', entries };
    } catch (error) {
        if (isErrnoException(error) && (error.code === 'ENOENT' || error.code === 'ENOTDIR')) {
            return { status: 'missing' };
        }
        return { status: 'error' };
    }
}

function readPackagedDirectoryEntryKinds(directoryPath: string): Promise<TDirectoryReadResult> {
    if (packagedDirectoryEntryCache.has(directoryPath)) {
        const cachedEntries = packagedDirectoryEntryCache.get(directoryPath) ?? null;
        packagedDirectoryEntryCache.delete(directoryPath);
        packagedDirectoryEntryCache.set(directoryPath, cachedEntries);
        return Promise.resolve(cachedEntries === null ? { status: 'missing' } : { status: 'ok', entries: cachedEntries });
    }

    const existing = inFlightDirectoryReads.get(directoryPath);
    if (existing) {
        return existing;
    }

    const readPromise = readUncachedDirectoryEntryKinds(directoryPath)
        .then((result) => {
            if (result.status !== 'error') {
                const oldestKey = packagedDirectoryEntryCache.keys().next().value;
                if (oldestKey !== undefined && packagedDirectoryEntryCache.size >= PACKAGED_DIRECTORY_ENTRY_CACHE_MAX_ENTRIES) {
                    packagedDirectoryEntryCache.delete(oldestKey);
                }
                packagedDirectoryEntryCache.set(directoryPath, result.status === 'ok' ? result.entries : null);
            }
            return result;
        })
        .finally(() => {
            inFlightDirectoryReads.delete(directoryPath);
        });
    inFlightDirectoryReads.set(directoryPath, readPromise);
    return readPromise;
}

// Electron answers a stat inside app.asar by constructing an fs.Stats, which
// Node deprecates (DEP0180), so the packaged app printed that warning on its
// first request. A directory listing reports the entry kind without one.
async function readStaticEntryKind(entryPath: string): Promise<TStaticEntryKindResult> {
    const name = basename(entryPath);
    const directoryPath = dirname(entryPath);
    if (isPackagedDirectoryCacheEnabled()) {
        const result = await readPackagedDirectoryEntryKinds(directoryPath);
        if (result.status === 'error') {
            return { status: 'error' };
        }
        return { status: 'ok', kind: result.status === 'ok' ? (result.entries.get(name) ?? null) : null };
    }

    try {
        const entry = (await readdir(directoryPath, { withFileTypes: true })).find((candidate) => candidate.name === name);
        return { status: 'ok', kind: entry?.isFile() ? 'file' : entry?.isDirectory() ? 'directory' : null };
    } catch (error) {
        if (isErrnoException(error) && (error.code === 'ENOENT' || error.code === 'ENOTDIR')) {
            return { status: 'ok', kind: null };
        }
        return { status: 'error' };
    }
}

const BY_CONTENT_WASM_PATH_PATTERN = /^wasm\/by-content\/[a-f0-9]{64}\/(evb-[a-z0-9-]+\.(?:wasm|mjs))$/u;

function rewritePackagedAliasPath(normalizedPosixPath: string): string {
    // Desktop excludes duplicate content-addressed browser WASM cohorts from
    // app.asar and serves those URLs unconditionally from the identical
    // canonical files under wasm/. Running the rewrite unconditionally keeps
    // unpackaged CI E2E on the exact same resolution path as packaged builds.
    const match = BY_CONTENT_WASM_PATH_PATTERN.exec(normalizedPosixPath);
    return match ? `wasm/${match[1]!}` : normalizedPosixPath;
}

async function resolveUncachedStaticFilePath(url: URL): Promise<IStaticPathResolutionResult> {
    if (url.hostname !== APP_PROTOCOL_HOST) {
        return { resolvedPath: null, cacheable: true };
    }

    let decodedPathname: string;
    try {
        decodedPathname = decodeURIComponent(url.pathname);
    } catch {
        return { resolvedPath: null, cacheable: true };
    }
    const normalizedPath = normalize(decodedPathname.replace(/^\/+/u, ''));
    const normalizedPosixPath = normalizedPath.replaceAll('\\', '/');
    const aliasedPath = rewritePackagedAliasPath(normalizedPosixPath);
    const candidatePath = join(config.renderer.staticRoot, aliasedPath);
    const relativePath = relative(config.renderer.staticRoot, candidatePath);
    if (relativePath.startsWith('..') || relativePath === '..' || isAbsolute(relativePath)) {
        return { resolvedPath: null, cacheable: true };
    }

    let sawReadError = false;
    const candidateResult = await readStaticEntryKind(candidatePath);
    if (candidateResult.status === 'error') {
        sawReadError = true;
    } else if (candidateResult.kind === 'file') {
        return { resolvedPath: candidatePath, cacheable: true };
    } else if (candidateResult.kind === 'directory') {
        const indexPath = join(candidatePath, 'index.html');
        const indexResult = await readStaticEntryKind(indexPath);
        if (indexResult.status === 'error') {
            sawReadError = true;
        } else if (indexResult.kind === 'file') {
            return { resolvedPath: indexPath, cacheable: true };
        }
    }

    if (!extname(normalizedPath)) {
        const fallbackPath = join(
            config.renderer.staticRoot,
            normalizedPath === 'electron' || normalizedPath.startsWith('electron/') ? 'electron/index.html' : 'index.html',
        );
        const fallbackResult = await readStaticEntryKind(fallbackPath);
        if (fallbackResult.status === 'error') {
            sawReadError = true;
        } else if (fallbackResult.kind === 'file') {
            return { resolvedPath: fallbackPath, cacheable: true };
        }
    }

    return { resolvedPath: null, cacheable: !sawReadError };
}

export function setupAppProtocolHandler() {
    if (isHandlerRegistered || config.isDev) {
        return;
    }
    if (!app.isReady()) {
        throw new Error('App protocol handler must be registered after Electron app readiness');
    }

    isHandlerRegistered = true;
    protocol.handle(APP_PROTOCOL_SCHEME, async (request) => {
        const url = new URL(request.url);
        const filePath = await resolveStaticFilePath(url);
        if (!filePath) {
            return createResponse('Not found', {
                status: 404,
                headers: { 'content-security-policy': await resolveProductionContentSecurityPolicy() },
            });
        }

        const response = await net.fetch(pathToFileURL(filePath).toString());
        const headers = new Headers(response.headers);
        const ext = extname(filePath).toLowerCase();
        const mimeType = MIME_TYPES.get(ext);
        if (mimeType) {
            headers.set('content-type', mimeType);
        }
        if (ext === '.html' || !headers.has('content-security-policy')) {
            headers.set(
                'content-security-policy',
                await resolveProductionContentSecurityPolicy(config.renderer.staticRoot, {
                    refresh: ext === '.html' && !isPackagedDirectoryCacheEnabled(),
                }),
            );
        }
        return new Response(response.body, {
            status: response.status,
            statusText: response.statusText,
            headers,
        });
    });
}
