/**
 * Private nonproduction update feed for the M26 rehearsals (docs/gpui-migration.md 13.1, 13.2 U3).
 *
 * One process serves one release store on two loopback listeners with the same routes:
 *
 * - HTTPS with a per-run CA (PEM and DER written to the work directory) for the native selector's
 *   `Endpoints::loopback(origin)` and for Landing's own upstream reads, which require HTTPS;
 * - plain HTTP for an Electron predecessor built against this feed, so no machine-wide trust change
 *   is needed on the rehearsal host.
 *
 * Release selection is the shipped Landing code: `landing/server/api/releases/latest.get.ts` and the
 * download redirect run in-process on h3 with their Nitro auto-imports supplied here. Their GitHub API and
 * mirror reads go to this server's HTTPS listener. Nothing listens beyond 127.0.0.1 and every outbound
 * fetch in this process to a non-loopback host is refused.
 */
import { execFileSync } from 'node:child_process';
import { createHash, randomBytes, randomUUID, X509Certificate } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { pipeline } from 'node:stream/promises';
import { chmod, mkdir, readdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { createServer as createHttpServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import { createServer as createHttpsServer } from 'node:https';
import { join, resolve } from 'node:path';
import { getCACertificates, setDefaultCACertificates } from 'node:tls';
import { fileURLToPath, pathToFileURL } from 'node:url';
import * as h3 from 'h3';
import * as v from 'valibot';
import { compareSemverTags, isNightlyVersion, isReleaseTagForChannel } from '@contracts/releaseChannels.mjs';
import { parseNextReleaseVersion } from '../../../landing/shared/nextRelease';
import { androidReleaseNames } from '@contracts/androidVersionCode.mjs';
import { parseUpdateInfo } from 'electron-updater/out/providers/Provider.js';
import { nativeMarker, nativeMarkerFile, windowsFloor } from '../desktopReleaseFiles.mjs';
import { GITHUB_OWNER, GITHUB_REPO, PRIVATE_FEED_ROUTES } from './privateFeedRoutes';

export { GITHUB_OWNER, GITHUB_REPO, PRIVATE_FEED_ROUTES };

const REPO_ROOT = fileURLToPath(new URL('../../../', import.meta.url));
const CHECKSUM_ASSET = 'SHA256SUMS';
/** Published to GitHub only; scripts/release/publish-release-mirror.mjs keeps it off the mirror. */
export const GITHUB_ONLY_PRODUCER_ARCHIVE = 'release-shared-build.tar';
const ASSET_NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,254}$/u;

export type TPrivateFeedSource = 'github' | 'mirror';
/** `missing` 404, `unavailable` 503, `corrupt` same length with flipped bytes, `truncate` half the declared body then a reset. */
export type TPrivateFeedFault = 'missing' | 'unavailable' | 'corrupt' | 'truncate';

export interface IPrivateFeedAssetInput {
    readonly name: string;
    /** Bytes, or the path of a regular file streamed on each request. */
    readonly source: Buffer | string;
}

export interface IPrivateFeedReleaseInput {
    readonly tag: string;
    readonly publishedAt: string;
    readonly assets: readonly IPrivateFeedAssetInput[];
}

export interface IPrivateFeedPolicy {
    /** Landing `releaseStableTags` pins, in order. */
    readonly stableTags: readonly string[];
    readonly withdrawnTags: readonly string[];
    readonly canaryTag: string | null;
    readonly canaryPercent: number;
    /** The activated Nightly (mirror pointer). `null` deactivates the Nightly channel. */
    readonly activeNightlyTag: string | null;
    /** Only this Next tag is unwithdrawn during an installed upgrade (when `publishedNextTags` is null). */
    readonly activeNextTag: string | null;
    /** Explicit set of published Next tags visible in the catalog (so withdrawing one falls back to earlier tags). */
    readonly publishedNextTags: readonly string[] | null;
    /** The stable mirror pointer. `null` keeps it absent. */
    readonly activeStableTag: string | null;
}

export interface IPrivateFeedFault {
    readonly source: TPrivateFeedSource;
    readonly tag: string;
    readonly name: string;
    readonly fault: TPrivateFeedFault;
}

export interface IPrivateFeedRequest {
    readonly scheme: 'http' | 'https';
    readonly method: string;
    readonly path: string;
    readonly status: number;
}

interface IStoredAsset {
    readonly name: string;
    readonly size: number;
    readonly sha256: string;
    readonly sha512: string;
    readonly source: Buffer | string;
}

interface IStoredRelease {
    readonly tag: string;
    readonly publishedAt: string;
    readonly nightly: boolean;
    readonly next: boolean;
    /** Next publishes nine files. Only Electron includes SHA256SUMS. */
    readonly assets: ReadonlyMap<string, IStoredAsset>;
}

export interface IPrivateFeedTls {
    readonly caPemPath: string;
    readonly caDerPath: string;
    readonly caPem: string;
}

export interface IPrivateFeedHandle {
    readonly httpsOrigin: string;
    readonly httpOrigin: string;
    readonly tls: IPrivateFeedTls;
    readonly controlToken: string;
    /** Values that replace the production update endpoints in an Electron predecessor (HTTP listener). */
    readonly predecessorEndpoints: IPredecessorEndpoints;
    readonly requests: readonly IPrivateFeedRequest[];
    policy(): IPrivateFeedPolicy;
    setPolicy(patch: Partial<IPrivateFeedPolicy>): void;
    setFault(fault: IPrivateFeedFault): void;
    clearFaults(): void;
    asset(tag: string, name: string): { size: number; sha256: string; sha512: string } | null;
    close(): Promise<void>;
}

export interface IPredecessorEndpoints {
    readonly landingLatest: string;
    readonly githubDownload: string;
    readonly stableMirrorMetadata: string;
    readonly stableMirrorReleases: string;
    readonly nightlyMirrorMetadata: string;
    readonly nightlyMirrorReleases: string;
}

export interface IGithubReleaseAsset {
    id: number;
    name: string;
    size: number;
    state: 'uploaded';
    digest: string;
    content_type: string;
    browser_download_url: string;
    created_at: string;
    updated_at: string;
}

export interface IGithubReleaseRecord {
    id: number;
    tag_name: string;
    name: string;
    draft: boolean;
    prerelease: boolean;
    created_at: string;
    published_at: string;
    html_url: string;
    assets: IGithubReleaseAsset[];
}

export interface IStartPrivateFeedOptions {
    readonly workDir: string;
    readonly releases: readonly IPrivateFeedReleaseInput[];
    readonly policy?: Partial<IPrivateFeedPolicy>;
    /** Staged after the package build embeds this run's CA. Only predeclared tags can be loaded. */
    readonly deferred?: ReadonlyMap<string, () => Promise<IPrivateFeedReleaseInput>>;
    /** 0 picks an ephemeral port. A predecessor build bakes in a fixed HTTP port. */
    readonly httpPort?: number;
    readonly httpsPort?: number;
    /** A directory of `openDrillTls`. The default is a new certificate for this run only. */
    readonly tlsDir?: string;
}

function sha(algorithm: 'sha256' | 'sha512', bytes: Buffer, encoding: 'hex' | 'base64') {
    return createHash(algorithm).update(bytes).digest(encoding);
}

async function hashFile(path: string) {
    const sha256 = createHash('sha256');
    const sha512 = createHash('sha512');
    let size = 0;
    for await (const chunk of createReadStream(path)) {
        const bytes = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
        size += bytes.byteLength;
        sha256.update(bytes);
        sha512.update(bytes);
    }
    return { size, sha256: sha256.digest('hex'), sha512: sha512.digest('base64') };
}

async function storeAsset(input: IPrivateFeedAssetInput): Promise<IStoredAsset> {
    if (!ASSET_NAME.test(input.name)) {
        throw new Error(`Unsupported release asset name: ${input.name}`);
    }
    if (Buffer.isBuffer(input.source)) {
        if (input.source.byteLength === 0) {
            throw new Error(`Release asset ${input.name} is empty`);
        }
        return {
            name: input.name,
            size: input.source.byteLength,
            sha256: sha('sha256', input.source, 'hex'),
            sha512: sha('sha512', input.source, 'base64'),
            source: input.source,
        };
    }
    const info = await stat(input.source);
    if (!info.isFile() || info.size === 0) {
        throw new Error(`Release asset ${input.name} is not a non-empty regular file`);
    }
    return { name: input.name, ...(await hashFile(input.source)), source: input.source };
}

/** SHA256SUMS covers every other asset, the GitHub-only producer archive included. */
function checksumManifest(assets: readonly IStoredAsset[]) {
    return Buffer.from(
        [...assets]
            .filter(({ name }) => name !== CHECKSUM_ASSET)
            .sort((left, right) => left.name.localeCompare(right.name))
            .map(({ name, sha256 }) => `${sha256}  ${name}\n`)
            .join(''),
    );
}

async function storeRelease(input: IPrivateFeedReleaseInput): Promise<IStoredRelease> {
    const next = parseNextReleaseVersion(input.tag) !== null;
    if (!next && !isReleaseTagForChannel(input.tag, 'stable') && !isReleaseTagForChannel(input.tag, 'nightly')) {
        throw new Error(`Unsupported release tag: ${input.tag}`);
    }
    if (Number.isNaN(Date.parse(input.publishedAt))) {
        throw new Error(`Invalid publishedAt for ${input.tag}`);
    }
    const nightly = next || isNightlyVersion(input.tag.slice(1));
    const stored = await Promise.all(input.assets.map(storeAsset));
    const names = new Set(stored.map(({ name }) => name));
    if (names.size !== stored.length) {
        throw new Error(`Duplicate asset names in ${input.tag}`);
    }
    if (nightly && !next && !names.has(GITHUB_ONLY_PRODUCER_ARCHIVE)) {
        throw new Error(`Nightly ${input.tag} needs ${GITHUB_ONLY_PRODUCER_ARCHIVE}, as the protected release publishes it`);
    }
    if (!next) {
        const checksum = stored.find((asset) => asset.name === CHECKSUM_ASSET);
        const generated = checksumManifest(stored);
        if (checksum) {
            const manifest = (await assetBytes(checksum)).toString('utf8');
            if (manifest.split('\n').sort().join('\n') !== generated.toString().split('\n').sort().join('\n')) {
                throw new Error('SHA256SUMS does not match the supplied assets');
            }
        } else {
            stored.push(await storeAsset({ name: CHECKSUM_ASSET, source: generated }));
        }
    }
    const all = stored.sort((left, right) => left.name.localeCompare(right.name));
    return {
        tag: input.tag,
        publishedAt: new Date(input.publishedAt).toISOString().replace(/\.\d{3}Z$/u, 'Z'),
        nightly,
        next,
        assets: new Map(all.map((asset) => [asset.name, asset])),
    };
}

/** A CA and a 127.0.0.1 leaf. The CA key is deleted once the leaf is signed. */
async function createLoopbackTls(dir: string, { days, keepLeafKey }: { readonly days: number; readonly keepLeafKey: boolean }) {
    await mkdir(dir, { mode: 0o700 });
    const path = (name: string) => join(dir, name);
    const run = (args: string[]) => execFileSync('openssl', args, { stdio: ['ignore', 'ignore', 'pipe'] });
    const config = path('requests.cnf');
    // Set the digest and named-curve encoding explicitly. LibreSSL defaults
    // to SHA-1 and explicit curve parameters that current TLS clients refuse.
    const ec = [
        '-config',
        config,
        '-sha256',
        '-newkey',
        'ec',
        '-pkeyopt',
        'ec_paramgen_curve:prime256v1',
        '-pkeyopt',
        'ec_param_enc:named_curve',
        '-nodes',
    ];
    try {
        // LibreSSL appends -addext to the host's x509_extensions, which can
        // duplicate basicConstraints. Give both requests their own configuration.
        await writeFile(
            config,
            '[req]\ndistinguished_name=dn\n[dn]\nCN=Common Name\n[ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\nsubjectKeyIdentifier=hash\n',
        );
        run([
            'req',
            '-x509',
            ...ec,
            '-days',
            String(days),
            '-subj',
            '/CN=EVB private update rehearsal CA',
            '-extensions',
            'ca',
            '-keyout',
            path('ca.key'),
            '-out',
            path('ca.pem'),
        ]);
        run(['req', ...ec, '-subj', '/CN=127.0.0.1', '-keyout', path('leaf.key'), '-out', path('leaf.csr')]);
        await writeFile(
            path('leaf.ext'),
            'basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1,DNS:localhost\n',
        );
        run([
            'x509',
            '-sha256',
            '-req',
            '-in',
            path('leaf.csr'),
            '-CA',
            path('ca.pem'),
            '-CAkey',
            path('ca.key'),
            '-set_serial',
            `0x${randomBytes(12).toString('hex')}`,
            '-days',
            String(days),
            '-extfile',
            path('leaf.ext'),
            '-out',
            path('leaf.pem'),
        ]);
        run(['x509', '-in', path('ca.pem'), '-outform', 'DER', '-out', path('ca.der')]);

        await chmod(path('leaf.key'), 0o600);
        return await readLoopbackTls(dir);
    } finally {
        const spent = ['ca.key', 'leaf.csr', 'leaf.ext', 'requests.cnf', ...(keepLeafKey ? [] : ['leaf.key'])];
        await Promise.all(spent.map((name) => rm(path(name), { force: true })));
    }
}

async function readLoopbackTls(dir: string) {
    const path = (name: string) => join(dir, name);
    const cert = await readFile(path('leaf.pem'));
    if (Date.parse(new X509Certificate(cert).validTo) < Date.now()) {
        throw new Error(`The drill certificate in ${dir} has expired. Create a new one and rebuild the drill packages.`);
    }
    return {
        caPemPath: path('ca.pem'),
        caDerPath: path('ca.der'),
        caPem: await readFile(path('ca.pem'), 'utf8'),
        key: await readFile(path('leaf.key')),
        cert,
    };
}

/** Packages built elsewhere embed the CA, so it must exist before them and outlive one run of the feed. */
export async function openDrillTls(dir: string) {
    const exists = await stat(dir).then(
        () => true,
        () => false,
    );
    return exists ? readLoopbackTls(dir) : createLoopbackTls(dir, { days: 14, keepLeafKey: true });
}

function corrupt(bytes: Buffer) {
    const copy = Buffer.from(bytes);
    for (let index = 0; index < copy.byteLength; index += 997) {
        copy[index] = (copy[index] ?? 0) ^ 0xff;
    }
    return copy;
}

async function assetBytes(asset: IStoredAsset) {
    return Buffer.isBuffer(asset.source) ? asset.source : readFile(asset.source);
}

function isLoopbackUrl(input: string | URL) {
    try {
        const url = new URL(input);
        return (url.protocol === 'http:' || url.protocol === 'https:') && url.hostname === '127.0.0.1';
    } catch {
        return false;
    }
}

export const policySchema = v.strictObject({
    stableTags: v.exactOptional(v.array(v.string())),
    withdrawnTags: v.exactOptional(v.array(v.string())),
    canaryTag: v.exactOptional(v.nullable(v.string())),
    canaryPercent: v.exactOptional(v.pipe(v.number(), v.minValue(0), v.maxValue(100))),
    activeNightlyTag: v.exactOptional(v.nullable(v.string())),
    activeNextTag: v.exactOptional(v.nullable(v.string())),
    publishedNextTags: v.exactOptional(v.nullable(v.array(v.string()))),
    activeStableTag: v.exactOptional(v.nullable(v.string())),
});
const faultSchema = v.object({
    source: v.picklist(['github', 'mirror']),
    tag: v.string(),
    name: v.string(),
    fault: v.picklist(['missing', 'unavailable', 'corrupt', 'truncate']),
});
const controlSchema = v.strictObject({
    clearFaults: v.optional(v.boolean()),
    loadTag: v.optional(v.string()),
    policy: v.optional(policySchema),
    faults: v.optional(v.array(faultSchema)),
});
export type TPrivateFeedControl = v.InferOutput<typeof controlSchema>;

let activeFeed: IPrivateFeedHandle | null = null;

/** Nitro auto-imports the Landing handlers expect, backed by real h3. */
function installLandingRuntime(runtimeConfig: () => Record<string, string>) {
    async function $fetch(
        url: string,
        options: { headers?: Record<string, string>; query?: Record<string, unknown>; signal?: AbortSignal } = {},
    ) {
        const target = new URL(url);
        for (const [key, value] of Object.entries(options.query ?? {})) {
            target.searchParams.set(key, String(value));
        }
        const response = await fetch(target, { headers: options.headers ?? {}, ...(options.signal ? { signal: options.signal } : {}) });
        if (!response.ok) {
            await response.body?.cancel();
            throw Object.assign(new Error(`${target.href} answered HTTP ${response.status}`), {
                status: response.status,
                statusCode: response.status,
                response,
            });
        }
        return response.json();
    }
    const globals = {
        $fetch,
        createError: h3.createError,
        defineEventHandler: h3.defineEventHandler,
        getCookie: h3.getCookie,
        getQuery: h3.getQuery,
        getRouterParam: h3.getRouterParam,
        sendRedirect: h3.sendRedirect,
        setCookie: h3.setCookie,
        setHeader: h3.setHeader,
        useRuntimeConfig: runtimeConfig,
    };
    const previous = new Map(Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)]));
    Object.assign(globalThis, globals);
    return () => {
        for (const key of Object.keys(globals)) {
            const descriptor = previous.get(key);
            if (descriptor) {
                Object.defineProperty(globalThis, key, descriptor);
            } else {
                Reflect.deleteProperty(globalThis, key);
            }
        }
    };
}

async function loadLandingHandler(relativePath: string): Promise<h3.EventHandler> {
    const module: unknown = await import(pathToFileURL(resolve(REPO_ROOT, relativePath)).href);
    const handler = v.parse(v.object({ default: v.function() }), module).default;
    return h3.eventHandler((event) => handler(event));
}

function listen(server: Server, port: number) {
    return new Promise<number>((resolvePort, reject) => {
        server.once('error', reject);
        server.listen(port, '127.0.0.1', () => {
            server.off('error', reject);
            const address = server.address();
            if (!address || typeof address === 'string') {
                reject(new Error('Feed listener has no TCP address'));
                return;
            }
            resolvePort(address.port);
        });
    });
}

function closeServer(server: Server) {
    return new Promise<void>((resolveClose) => {
        server.close(() => resolveClose());
        server.closeAllConnections();
    });
}

export async function startPrivateUpdateFeed(options: IStartPrivateFeedOptions): Promise<IPrivateFeedHandle> {
    if (activeFeed) {
        throw new Error('One private update feed per process: Landing reads its runtime config from process globals.');
    }
    const releases = new Map<string, IStoredRelease>();
    for (const input of options.releases) {
        if (releases.has(input.tag)) {
            throw new Error(`Duplicate release ${input.tag}`);
        }
        const release = await storeRelease(input);
        await checkMetadata(release);
        releases.set(input.tag, release);
    }
    const newest = (nightly: boolean) =>
        [...releases.values()]
            .filter((release) => !release.next && release.nightly === nightly)
            .map(({ tag }) => tag)
            .sort(compareSemverTags)
            .at(-1) ?? null;
    let policy: IPrivateFeedPolicy = {
        stableTags: [],
        withdrawnTags: [],
        canaryTag: null,
        canaryPercent: 0,
        activeNightlyTag: newest(true),
        activeNextTag: null,
        publishedNextTags: null,
        activeStableTag: newest(false),
        ...options.policy,
    };
    const faults = new Map<string, TPrivateFeedFault>();
    const faultKey = (source: TPrivateFeedSource, tag: string, name: string) => `${source}\n${tag}\n${name}`;
    const requests: IPrivateFeedRequest[] = [];
    const controlToken = randomUUID();
    await mkdir(options.workDir, { recursive: true, mode: 0o700 });
    const tls = options.tlsDir
        ? await openDrillTls(options.tlsDir)
        : await createLoopbackTls(join(options.workDir, 'tls'), { days: 2, keepLeafKey: false });

    // Process-local trust only: Landing's upstream reads go to the HTTPS listener.
    const previousDefaultCAs = getCACertificates('default');
    setDefaultCACertificates([tls.caPem]);
    const originalFetch = globalThis.fetch;
    globalThis.fetch = (input, init) => {
        const url = input instanceof Request ? input.url : input;
        if (!isLoopbackUrl(url)) {
            return Promise.reject(new Error(`Private update feed refused a non-loopback request: ${String(url)}`));
        }
        return originalFetch(input, init);
    };

    let httpsOrigin = '';
    const records = new Map<string, IGithubReleaseRecord>();
    function record(release: IStoredRelease): IGithubReleaseRecord {
        const cached = records.get(release.tag);
        if (cached) {
            return cached;
        }
        const id = 1_000 + [...releases.keys()].indexOf(release.tag);
        const built: IGithubReleaseRecord = {
            id,
            tag_name: release.tag,
            name: release.tag,
            draft: false,
            prerelease: release.nightly,
            created_at: release.publishedAt,
            published_at: release.publishedAt,
            html_url: `${httpsOrigin}/${GITHUB_OWNER}/${GITHUB_REPO}/releases/tag/${encodeURIComponent(release.tag)}`,
            assets: [...release.assets.values()].map((asset, index) => ({
                id: id * 1_000 + index,
                name: asset.name,
                size: asset.size,
                state: 'uploaded',
                digest: `sha256:${asset.sha256}`,
                content_type: 'application/octet-stream',
                browser_download_url: `${httpsOrigin}${PRIVATE_FEED_ROUTES.githubDownload}${release.tag}/${asset.name}`,
                created_at: release.publishedAt,
                updated_at: release.publishedAt,
            })),
        };
        records.set(release.tag, built);
        return built;
    }
    // GitHub lists releases newest first.
    const catalog = () =>
        [...releases.values()]
            .sort(
                (left, right) =>
                    right.publishedAt.localeCompare(left.publishedAt) ||
                    compareSemverTags(right.tag.replace(/^next-/u, ''), left.tag.replace(/^next-/u, '')),
            )
            .map(record);
    function pointer(tag: string | null) {
        const release = tag ? releases.get(tag) : undefined;
        if (!release || release.next) {
            return null;
        }
        return {
            schemaVersion: 1,
            release: { tag: release.tag },
            assets: [...release.assets.values()]
                .filter(({ name }) => name !== GITHUB_ONLY_PRODUCER_ARCHIVE)
                .map(({ name, size, sha256 }) => ({ name, size, sha256 })),
        };
    }

    // Include future, deferred slots from the outset. Switching slots then
    // changes Landing's withdrawal cache key even on an immediate second load.
    const nextTags = [...new Set([...releases.keys(), ...(options.deferred?.keys() ?? [])])].filter(parseNextReleaseVersion);
    const restoreGlobals = installLandingRuntime(() => ({
        githubApiBase: `${httpsOrigin}${PRIVATE_FEED_ROUTES.githubApi}`,
        githubDownloadBase: `${httpsOrigin}${PRIVATE_FEED_ROUTES.githubDownloadBase}`,
        githubOwner: GITHUB_OWNER,
        githubRepo: GITHUB_REPO,
        githubToken: '',
        releaseMirrorBaseUrl: `${httpsOrigin}${PRIVATE_FEED_ROUTES.stableMirrorPublic.slice(0, -1)}`,
        releaseNightlyMirrorBaseUrl: `${httpsOrigin}${PRIVATE_FEED_ROUTES.nightlyMirrorPublic.slice(0, -1)}`,
        releaseStableTags: policy.stableTags.join(','),
        releaseCanaryTag: policy.canaryTag ?? '',
        releaseCanaryPercent: String(policy.canaryPercent),
        // Keep the real GitHub catalog mixed, including previously built and
        // future Next slots. When `publishedNextTags` is set, those tags stay
        // published so withdrawing a newer tag falls back to an earlier one.
        releaseWithdrawnTags: [
            ...policy.withdrawnTags,
            ...nextTags.filter((tag) =>
                policy.publishedNextTags !== null ? !policy.publishedNextTags.includes(tag) : tag !== policy.activeNextTag,
            ),
        ].join(','),
    }));
    function restoreRuntime() {
        globalThis.fetch = originalFetch;
        setDefaultCACertificates(previousDefaultCAs);
        restoreGlobals();
    }
    try {
        const landingNext = await loadLandingHandler('landing/server/api/releases/next.get.ts');
        const landingLatest = await loadLandingHandler('landing/server/api/releases/latest.get.ts');
        const landingDownload = await loadLandingHandler('landing/server/api/releases/download/[tag]/[asset].get.ts');

        function sendAsset(event: h3.H3Event, source: TPrivateFeedSource, release: IStoredRelease, asset: IStoredAsset) {
            const fault = faults.get(faultKey(source, release.tag, asset.name));
            const response = event.node.res;
            if (fault === 'missing') {
                throw h3.createError({ statusCode: 404, statusMessage: 'Not Found' });
            }
            if (fault === 'unavailable') {
                throw h3.createError({ statusCode: 503, statusMessage: 'Service Unavailable' });
            }
            response.writeHead(200, {
                'content-length': String(asset.size),
                'content-type': 'application/octet-stream',
                'cache-control': 'no-store',
            });
            if (event.method === 'HEAD') {
                response.end();
                return;
            }
            if (!fault && !Buffer.isBuffer(asset.source)) {
                return pipeline(createReadStream(asset.source), response);
            }
            return assetBytes(asset).then((bytes) => {
                if (fault === 'truncate') {
                    response.write(bytes.subarray(0, Math.floor(bytes.byteLength / 2)), () => response.destroy());
                    return;
                }
                response.end(fault === 'corrupt' ? corrupt(bytes) : bytes);
            });
        }

        function selfOrigin(event: h3.H3Event) {
            const socket = event.node.req.socket;
            return `${'encrypted' in socket && socket.encrypted ? 'https' : 'http'}://127.0.0.1:${socket.localPort}`;
        }

        function findAsset(tag: string, name: string, nightly: boolean, source: TPrivateFeedSource) {
            const release = releases.get(tag);
            const asset = release?.assets.get(name);
            if (!release || !asset || release.nightly !== nightly) {
                return null;
            }
            if (source === 'mirror' && (release.next || name === GITHUB_ONLY_PRODUCER_ARCHIVE)) {
                return null;
            }
            return { release, asset };
        }

        function authorize(event: h3.H3Event) {
            if (h3.getHeader(event, 'authorization') !== `Bearer ${controlToken}`) {
                throw h3.createError({ statusCode: 401, statusMessage: 'Unauthorized' });
            }
        }

        const router = h3.createRouter();
        router.get(PRIVATE_FEED_ROUTES.landingLatest, landingLatest);
        router.get(PRIVATE_FEED_ROUTES.landingNext, landingNext);
        router.use(`${PRIVATE_FEED_ROUTES.landingDownload}/:tag/:asset`, landingDownload, ['get', 'head']);
        router.get(
            `/api/repos/${GITHUB_OWNER}/${GITHUB_REPO}/releases`,
            h3.eventHandler((event) => {
                const query = h3.getQuery(event);
                const perPage = Math.min(100, Math.max(1, Number(query.per_page ?? 30)));
                const page = Math.max(1, Number(query.page ?? 1));
                return catalog().slice((page - 1) * perPage, page * perPage);
            }),
        );
        router.get(
            `${PRIVATE_FEED_ROUTES.githubReleaseByTag}:tag`,
            h3.eventHandler((event) => {
                const release = releases.get(h3.getRouterParam(event, 'tag', { decode: true }) ?? '');
                if (!release) {
                    throw h3.createError({ statusCode: 404, statusMessage: 'Not Found' });
                }
                return record(release);
            }),
        );
        // GitHub answers a release download with one redirect into its asset host.
        router.use(
            `${PRIVATE_FEED_ROUTES.githubDownload}:tag/:name`,
            h3.eventHandler((event) => {
                const tag = h3.getRouterParam(event, 'tag', { decode: true }) ?? '';
                const name = h3.getRouterParam(event, 'name', { decode: true }) ?? '';
                const release = releases.get(tag);
                if (!release?.assets.has(name) || faults.get(faultKey('github', tag, name)) === 'missing') {
                    throw h3.createError({ statusCode: 404, statusMessage: 'Not Found' });
                }
                return h3.sendRedirect(
                    event,
                    `${selfOrigin(event)}${PRIVATE_FEED_ROUTES.githubAssets}${tag}/${name}?private-signature=${randomUUID()}`,
                    302,
                );
            }),
            ['get', 'head'],
        );
        router.use(
            `${PRIVATE_FEED_ROUTES.githubAssets}:tag/:name`,
            h3.eventHandler((event) => {
                const tag = h3.getRouterParam(event, 'tag', { decode: true }) ?? '';
                const release = releases.get(tag);
                const asset = release?.assets.get(h3.getRouterParam(event, 'name', { decode: true }) ?? '');
                if (!release || !asset) {
                    throw h3.createError({ statusCode: 404, statusMessage: 'Not Found' });
                }
                return sendAsset(event, 'github', release, asset);
            }),
            ['get', 'head'],
        );
        for (const [nightly, publicRoot, objectRoot, pointerPath] of [
            [
                false,
                PRIVATE_FEED_ROUTES.stableMirrorPublic,
                PRIVATE_FEED_ROUTES.stableMirrorObjects,
                PRIVATE_FEED_ROUTES.stableMirrorPointer,
            ],
            [
                true,
                PRIVATE_FEED_ROUTES.nightlyMirrorPublic,
                PRIVATE_FEED_ROUTES.nightlyMirrorObjects,
                PRIVATE_FEED_ROUTES.nightlyMirrorPointer,
            ],
        ] as const) {
            router.use(
                pointerPath,
                h3.eventHandler((event) => {
                    const body = pointer(nightly ? policy.activeNightlyTag : policy.activeStableTag);
                    if (!body) {
                        throw h3.createError({ statusCode: 404, statusMessage: 'Not Found' });
                    }
                    h3.setHeader(event, 'cache-control', 'no-store');
                    return body;
                }),
                ['get', 'head'],
            );
            // The public mirror redirects once to the same object path with a signature. Landing reads the
            // checksum manifest of a non-production mirror without following redirects, so it is served directly.
            router.use(
                `${publicRoot}:tag/:name`,
                h3.eventHandler((event) => {
                    const tag = h3.getRouterParam(event, 'tag', { decode: true }) ?? '';
                    const name = h3.getRouterParam(event, 'name', { decode: true }) ?? '';
                    const found = findAsset(tag, name, nightly, 'mirror');
                    if (!found || faults.get(faultKey('mirror', tag, name)) === 'missing') {
                        throw h3.createError({ statusCode: 404, statusMessage: 'Not Found' });
                    }
                    if (name === CHECKSUM_ASSET) {
                        return sendAsset(event, 'mirror', found.release, found.asset);
                    }
                    return h3.sendRedirect(
                        event,
                        `${selfOrigin(event)}${objectRoot}${tag}/${name}?X-Private-Signature=${randomUUID()}`,
                        307,
                    );
                }),
                ['get', 'head'],
            );
            router.use(
                `${objectRoot}:tag/:name`,
                h3.eventHandler((event) => {
                    const found = findAsset(
                        h3.getRouterParam(event, 'tag', { decode: true }) ?? '',
                        h3.getRouterParam(event, 'name', { decode: true }) ?? '',
                        nightly,
                        'mirror',
                    );
                    if (!found || !('X-Private-Signature' in h3.getQuery(event))) {
                        throw h3.createError({ statusCode: 403, statusMessage: 'Forbidden' });
                    }
                    return sendAsset(event, 'mirror', found.release, found.asset);
                }),
                ['get', 'head'],
            );
        }
        router.get(
            `${PRIVATE_FEED_ROUTES.control}state`,
            h3.eventHandler((event) => {
                authorize(event);
                return { policy, faults: [...faults.entries()].map(([key, fault]) => ({ key, fault })), requests: requests.length };
            }),
        );
        router.post(
            `${PRIVATE_FEED_ROUTES.control}state`,
            h3.eventHandler(async (event) => {
                authorize(event);
                const control = v.safeParse(controlSchema, await h3.readBody(event));
                if (!control.success) {
                    throw h3.createError({ statusCode: 400, statusMessage: 'Invalid feed control' });
                }
                const { loadTag } = control.output;
                if (loadTag !== undefined) {
                    const load = options.deferred?.get(loadTag);
                    if (!load || releases.has(loadTag)) {
                        throw h3.createError({ statusCode: 409, statusMessage: 'Unexpected or already loaded tag' });
                    }
                    const release = await storeRelease(await load());
                    if (release.tag !== loadTag) {
                        throw h3.createError({ statusCode: 409, statusMessage: 'Wrong release for deferred tag' });
                    }
                    await checkMetadata(release);
                    releases.set(loadTag, release);
                }
                applyControl(control.output);
                return { policy };
            }),
        );
        router.get(
            `${PRIVATE_FEED_ROUTES.control}requests`,
            h3.eventHandler((event) => {
                authorize(event);
                return requests;
            }),
        );

        function applyControl(control: TPrivateFeedControl) {
            if (control.policy) {
                setPolicy(control.policy);
            }
            if (control.clearFaults) {
                faults.clear();
            }
            for (const fault of control.faults ?? []) {
                faults.set(faultKey(fault.source, fault.tag, fault.name), fault.fault);
            }
        }
        function setPolicy(patch: Partial<IPrivateFeedPolicy>) {
            policy = { ...policy, ...v.parse(policySchema, patch) };
        }

        const app = h3.createApp({
            onAfterResponse(event) {
                requests.push({
                    scheme: selfOrigin(event).startsWith('https') ? 'https' : 'http',
                    method: event.method,
                    path: event.path,
                    status: event.node.res.statusCode,
                });
            },
            onError(error, event) {
                const statusCode = h3.isError(error) ? error.statusCode : 500;
                requests.push({
                    scheme: selfOrigin(event).startsWith('https') ? 'https' : 'http',
                    method: event.method,
                    path: event.path,
                    status: statusCode,
                });
            },
        });
        app.use(router);
        const listener = h3.toNodeListener(app);
        const nodeListener = (request: IncomingMessage, response: ServerResponse) => {
            void listener(request, response);
        };
        const httpsServer = createHttpsServer({ key: tls.key, cert: tls.cert }, nodeListener);
        const httpServer = createHttpServer(nodeListener);
        let httpsPort: number;
        let httpPort: number;
        try {
            httpsPort = await listen(httpsServer, options.httpsPort ?? 0);
            httpPort = await listen(httpServer, options.httpPort ?? 0);
        } catch (error) {
            await Promise.all([closeServer(httpsServer), closeServer(httpServer)]);
            throw error;
        }
        httpsOrigin = `https://127.0.0.1:${httpsPort}`;
        const httpOrigin = `http://127.0.0.1:${httpPort}`;
        const handle: IPrivateFeedHandle = {
            httpsOrigin,
            httpOrigin,
            tls: { caPemPath: tls.caPemPath, caDerPath: tls.caDerPath, caPem: tls.caPem },
            controlToken,
            predecessorEndpoints: predecessorEndpointsFor(httpOrigin),
            requests,
            policy: () => policy,
            setPolicy,
            setFault: (fault) => applyControl({ faults: [fault] }),
            clearFaults: () => faults.clear(),
            asset: (tag, name) => {
                const asset = releases.get(tag)?.assets.get(name);
                return asset ? { size: asset.size, sha256: asset.sha256, sha512: asset.sha512 } : null;
            },
            async close() {
                await Promise.all([closeServer(httpsServer), closeServer(httpServer)]);
                restoreRuntime();
                activeFeed = null;
            },
        };
        activeFeed = handle;
        return handle;
    } catch (error) {
        restoreRuntime();
        throw error;
    }
}

/** The private replacement for each production update endpoint an Electron predecessor compiles in. */
export function predecessorEndpointsFor(origin: string): IPredecessorEndpoints {
    const base = origin.replace(/\/+$/u, '');
    return {
        landingLatest: `${base}${PRIVATE_FEED_ROUTES.landingLatest}`,
        githubDownload: `${base}${PRIVATE_FEED_ROUTES.githubDownload.slice(0, -1)}`,
        stableMirrorMetadata: `${base}${PRIVATE_FEED_ROUTES.stableMirrorPointer}`,
        stableMirrorReleases: `${base}${PRIVATE_FEED_ROUTES.stableMirrorPublic.slice(0, -1)}`,
        nightlyMirrorMetadata: `${base}${PRIVATE_FEED_ROUTES.nightlyMirrorPointer}`,
        nightlyMirrorReleases: `${base}${PRIVATE_FEED_ROUTES.nightlyMirrorPublic.slice(0, -1)}`,
    };
}

/** electron-builder's `latest*.yml` shape, as the strict native parser and electron-updater read it. */
export function electronBuilderFeed(
    version: string,
    artifact: { name: string; bytes: Buffer },
    extra: readonly { name: string; bytes: Buffer }[] = [],
    releaseDate = '2026-12-20T00:00:00.000Z',
) {
    const entry = ({ name, bytes }: { name: string; bytes: Buffer }) =>
        `  - url: ${name}\n    sha512: ${sha('sha512', bytes, 'base64')}\n    size: ${bytes.byteLength}\n`;
    return Buffer.from(
        `version: ${version}\nfiles:\n${[artifact, ...extra].map(entry).join('')}path: ${artifact.name}\nsha512: ${sha('sha512', artifact.bytes, 'base64')}\nreleaseDate: '${releaseDate}'\n`,
    );
}

/** Deterministic non-installer bytes, labelled so they can never pass for a package. */
export function fixtureBytes(label: string, size = 48 * 1024) {
    const header = Buffer.from(`EVB private update rehearsal fixture, not an installer: ${label}\n`);
    const chunks: Buffer[] = [header];
    let length = header.byteLength;
    let block = createHash('sha512').update(label).digest();
    while (length < size) {
        chunks.push(block);
        length += block.byteLength;
        block = createHash('sha512').update(block).digest();
    }
    return Buffer.concat(chunks).subarray(0, size);
}

/**
 * A release with the production asset names (Windows x64 and ARM64 NSIS, macOS ARM64 DMG and update ZIP, Linux
 * amd64 and arm64 deb, provenance, Android, feeds) and fixture bytes. `wrongArch` swaps the two Windows feeds.
 * `native` is the set of the native app: its marker, no block maps or provenance, the oldest Windows in its feeds, only the ZIP on macOS.
 */
export function syntheticDesktopRelease(
    tag: string,
    options: { publishedAt?: string; wrongArch?: boolean; native?: boolean } = {},
): IPrivateFeedReleaseInput {
    const version = tag.slice(1);
    const prefix = `EVB-Viewer-${version}`;
    const file = (name: string) => ({ name, bytes: fixtureBytes(`${tag}/${name}`) });
    const winX64 = file(`${prefix}-x64-setup.exe`);
    const winArm64 = file(`${prefix}-arm64-setup.exe`);
    const macZip = file(`${prefix}-arm64.zip`);
    const macDmg = file(`${prefix}-arm64.dmg`);
    const other = [
        ...(options.native
            ? []
            : [
                  `${prefix}-x64-setup.exe.blockmap`,
                  `${prefix}-arm64-setup.exe.blockmap`,
                  `${prefix}-arm64.dmg.blockmap`,
                  `${prefix}-win-x64-provenance.json`,
                  `${prefix}-win-arm64-provenance.json`,
              ]),
        `${prefix}-amd64.deb`,
        `${prefix}-arm64.deb`,
        ...Object.values(androidReleaseNames(tag)),
        GITHUB_ONLY_PRODUCER_ARCHIVE,
    ].map(file);
    const floor = Buffer.from(options.native ? `minimumSystemVersion: ${windowsFloor}\n` : '');
    const x64Feed = Buffer.concat([electronBuilderFeed(version, winX64), floor]);
    const arm64Feed = Buffer.concat([electronBuilderFeed(version, winArm64), floor]);
    const assets = [
        winX64,
        winArm64,
        macZip,
        macDmg,
        ...other,
        ...(options.native ? [{ name: nativeMarkerFile, bytes: Buffer.from(nativeMarker(version, '0'.repeat(40))) }] : []),
        { name: 'latest-win-x64.yml', bytes: options.wrongArch ? arm64Feed : x64Feed },
        { name: 'latest-win-arm64.yml', bytes: options.wrongArch ? x64Feed : arm64Feed },
        { name: 'latest-mac.yml', bytes: electronBuilderFeed(version, macZip, options.native ? [] : [macDmg]) },
    ];
    return {
        tag,
        publishedAt: options.publishedAt ?? '2026-12-20T00:00:00Z',
        assets: assets.map(({ name, bytes }) => ({ name, source: bytes })),
    };
}

/** Use a curated release directory. Never follow symlinks or read paths from the YAML. */
export async function releaseFromDirectory(tag: string, dir: string, publishedAt: string): Promise<IPrivateFeedReleaseInput> {
    const entries = await readdir(dir, { withFileTypes: true });
    const assets = entries
        // The receipt that CI puts next to its packages is not a release file.
        .filter((entry) => entry.isFile() && !entry.name.startsWith('native-build-binding-'))
        .map(({ name }) => {
            if (
                !name.startsWith('EVB-Viewer-' + tag.slice(1) + '-') &&
                ![
                    'latest-mac.yml',
                    'latest-win-x64.yml',
                    'latest-win-arm64.yml',
                    nativeMarkerFile,
                    GITHUB_ONLY_PRODUCER_ARCHIVE,
                    CHECKSUM_ASSET,
                ].includes(name)
            ) {
                throw new Error('Unexpected file in the private release directory: ' + name);
            }
            return { name, source: join(dir, name) };
        });
    return { tag, publishedAt, assets };
}

async function checkMetadata(release: IStoredRelease) {
    for (const metadata of release.assets.values()) {
        if (!/^(?:latest|next-).*\.yml$/u.test(metadata.name)) {
            continue;
        }
        const feed = parseUpdateInfo((await assetBytes(metadata)).toString('utf8'), metadata.name, new URL('file:///' + metadata.name));
        const primary = release.assets.get(feed.path);
        if (
            feed.version !== (parseNextReleaseVersion(release.tag) ?? release.tag.slice(1)) ||
            !primary ||
            primary.sha512 !== feed.sha512 ||
            !feed.files.some((file) => file.url === feed.path)
        ) {
            throw new Error('Invalid updater version or path in ' + metadata.name);
        }
        for (const file of feed.files) {
            const target = release.assets.get(file.url);
            if (!target || target.sha512 !== file.sha512 || target.size !== file.size) {
                throw new Error('Updater digest or size mismatch for ' + file.url);
            }
        }
    }
}
