import { createHash, createHmac } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { gzipSync } from 'node:zlib';
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseEnv } from 'node:util';
import { pick } from 'es-toolkit';
import * as v from 'valibot';
import {
    EVB_OCR_MODELS_REF,
    getOcrModelDownloadUrl,
    getOcrModelSourcePath,
    OCR_LANGUAGE_MODEL_BYTES,
    OCR_LANGUAGE_MODEL_SHA256,
    OCR_MODEL_CODES,
} from '@contracts/ocrLanguages';
import { getCliErrorMessage } from './lib/cli-error.mjs';
import { getWebDeployVendorDependencies } from './check-web-deploy-source.mjs';
import { acquireProductionDeployLock, shouldCopyPrivateDeployPath } from './deployVercelPrivate.mjs';
import { promoteCiBrowserWasm } from './promote-ci-browser-wasm.mjs';
import { assertTransferredWasmOutput } from './wasm-transfer.mjs';
import { BROWSER_WASM_CONTENT_DIRECTORY, BROWSER_WASM_IMMUTABLE_CACHE, readStagedBrowserWasmCohorts } from './stage-browser-wasm.mjs';
import { resolveViewerAppVersion } from './lib/release-version.mjs';

interface IS3RequestOptions {
    body?: string | Buffer<ArrayBuffer>;
    headers?: Record<string, string>;
    query?: string;
}

interface IAsset {
    key: string;
    body: Buffer<ArrayBuffer>;
    sha256: string;
}

const projectRoot = path.resolve(import.meta.dirname, '..');
const endpoint = 'https://storage.yandexcloud.net';
const digest = (bytes: string | Buffer) => createHash('sha256').update(bytes).digest('hex');

function command(executable: string, args: string[]) {
    return execFileSync(executable, args, {
        cwd: projectRoot,
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'inherit'],
    }).trim();
}

const DEFAULT_UPLOAD_CONCURRENCY = 16;

export async function batches<TInput, TOutput>(
    items: TInput[],
    task: (item: TInput) => Promise<TOutput>,
    concurrency = DEFAULT_UPLOAD_CONCURRENCY,
) {
    if (items.length === 0) {
        return [] as TOutput[];
    }
    const limit = Math.max(1, Math.min(concurrency, items.length));
    const output = new Array<TOutput>(items.length);
    let nextIndex = 0;
    const failure: { error: unknown; hasError: boolean } = {
        error: undefined,
        hasError: false,
    };

    async function worker() {
        while (!failure.hasError) {
            const index = nextIndex;
            nextIndex += 1;
            if (index >= items.length) {
                return;
            }
            try {
                output[index] = await task(items[index]!);
            } catch (error) {
                if (!failure.hasError) {
                    failure.hasError = true;
                    failure.error = error;
                }
                return;
            }
        }
    }

    await Promise.all(Array.from({ length: limit }, () => worker()));
    if (failure.hasError) {
        throw failure.error;
    }
    return output;
}

/**
 * Reads an unneeded response to its end. Cancelling it instead resets its HTTP/2 stream, and Object Storage answers
 * the resets of a whole build's uploads by closing the connection's streams with `ENHANCE_YOUR_CALM`.
 */
async function discard(response: Response) {
    await response.arrayBuffer();
}

function storage(credentials: NodeJS.ProcessEnv) {
    const accessKey = credentials.YANDEX_S3_ACCESS_KEY_ID ?? credentials.MIRROR_S3_ACCESS_KEY_ID;
    const secretKey = credentials.YANDEX_S3_SECRET_KEY ?? credentials.MIRROR_S3_SECRET_KEY;
    if (!accessKey || !secretKey) {
        throw new Error('Set YANDEX_S3_ACCESS_KEY_ID and YANDEX_S3_SECRET_KEY in .env.yandex.local or the environment.');
    }
    return async (
        method: 'GET' | 'HEAD' | 'PUT' | 'DELETE',
        key: string,
        { body = '', headers = {}, query = '' }: IS3RequestOptions = {},
    ) => {
        const uri = `/${key.split('/').map(encodeURIComponent).join('/')}`;
        const timestamp = new Date().toISOString().replace(/[:-]|\.\d{3}/gu, '');
        const day = timestamp.slice(0, 8);
        const scope = `${day}/ru-central1/s3/aws4_request`;
        headers = {
            host: 'storage.yandexcloud.net',
            'x-amz-date': timestamp,
            'x-amz-content-sha256': digest(body),
            ...headers,
        };
        const names = Object.keys(headers).sort();
        const canonical = [
            method,
            uri,
            query,
            names.map((name) => `${name}:${headers[name] ?? ''}\n`).join(''),
            names.join(';'),
            digest(body),
        ].join('\n');
        let signingKey = Buffer.from(`AWS4${secretKey}`);
        for (const part of [day, 'ru-central1', 's3', 'aws4_request']) {
            signingKey = createHmac('sha256', signingKey).update(part).digest();
        }
        const signature = createHmac('sha256', signingKey)
            .update(`AWS4-HMAC-SHA256\n${timestamp}\n${scope}\n${digest(canonical)}`)
            .digest('hex');
        headers.Authorization = `AWS4-HMAC-SHA256 Credential=${accessKey}/${scope}, SignedHeaders=${names.join(';')}, Signature=${signature}`;
        const response = await fetch(`${endpoint}${uri}${query ? `?${query}` : ''}`, {
            method,
            headers,
            body: method === 'PUT' ? body : null,
            signal: AbortSignal.timeout(120_000),
            redirect: 'error',
        }).catch((error: unknown) => {
            throw new Error(`Yandex ${method} ${key}: ${getCliErrorMessage(error)}`, { cause: error });
        });
        const createConflict = headers['if-none-match'] === '*' && [409, 412].includes(response.status);
        if (!response.ok && !createConflict && !(response.status === 404 && ['GET', 'HEAD'].includes(method))) {
            await discard(response);
            throw new Error(`Yandex ${method} ${key}: HTTP ${response.status}`);
        }
        return response;
    };
}

async function sanitizeSource(source: string) {
    const vendors = getWebDeployVendorDependencies(source);
    async function visit(directory: string): Promise<void> {
        for (const entry of await readdir(directory, { withFileTypes: true })) {
            const name = path.join(directory, entry.name);
            if (entry.isDirectory()) {
                await visit(name);
            } else if (!shouldCopyPrivateDeployPath(name, source, 'viewer', vendors)) {
                await rm(name, {
                    recursive: true,
                    force: true,
                });
            } else if (entry.isSymbolicLink()) {
                throw new Error(`Deployment source contains a symbolic link: ${name}`);
            }
        }
    }
    await visit(source);
    const manifestPath = path.join(source, 'package.json');
    const manifest = v.parse(
        v.looseObject({ scripts: v.record(v.string(), v.string()) }),
        JSON.parse(await readFile(manifestPath, 'utf8')),
    );
    delete manifest.scripts.prepare;
    await writeFile(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
    const registry = path.join(source, 'packages/contracts/ocrLanguages.ts');
    let rewritten = await readFile(registry, 'utf8');
    const upstream = 'https://raw.githubusercontent.com/evb0110/evb-ocr-models/${EVB_OCR_MODELS_REF}/';
    const mirrorPrefix = '/ocr-models/${EVB_OCR_MODELS_REF}/';
    if (rewritten.split(upstream).length !== 2) {
        throw new Error(`OCR download contract changed; expected exactly one upstream URL template (${upstream}).`);
    }
    rewritten = rewritten.replace(upstream, mirrorPrefix);
    await writeFile(registry, rewritten);
}

function contentType(key: string) {
    const extension = path.extname(key);
    const types: Record<string, string> = {
        '.html': 'text/html; charset=utf-8',
        '.js': 'text/javascript',
        '.mjs': 'text/javascript',
        '.json': 'application/json',
        '.css': 'text/css',
        '.wasm': 'application/wasm',
        '.svg': 'image/svg+xml',
        '.png': 'image/png',
        '.ico': 'image/x-icon',
        '.jpg': 'image/jpeg',
        '.webp': 'image/webp',
        '.woff2': 'font/woff2',
        '.ttf': 'font/ttf',
        '.otf': 'font/otf',
        '.xml': 'application/xml',
        '.txt': 'text/plain; charset=utf-8',
        '.pdf': 'application/pdf',
    };
    return types[extension] ?? 'application/octet-stream';
}

// Object Storage serves an object as it was stored and never compresses it, so files the app reads whole are stored
// gzip-encoded: a phone then downloads the engines a PDF open waits on at a third of their size. Range reads see
// stored bytes, so PDFs and other files read by range stay as they are.
const GZIP_EXTENSIONS = new Set(['.html', '.js', '.mjs', '.json', '.css', '.wasm', '.svg', '.xml', '.txt', '.ttf', '.otf']);
const storedEncoding = (key: string) => (GZIP_EXTENSIONS.has(path.extname(key)) ? 'gzip' : null);

const enginePrefix = `${BROWSER_WASM_CONTENT_DIRECTORY}/`;
const revalidate = 'no-cache, max-age=0, must-revalidate';

export function mirrorWasmKeys(root: string) {
    return new Set(
        readStagedBrowserWasmCohorts(root)
            .filter(({ mirror }) => mirror)
            .flatMap(({ members }) => members.map(({ key }) => key)),
    );
}

export const isPublishedToMirror = (key: string, engineKeys: ReadonlySet<string>) =>
    !key.startsWith('pdf/') && !key.startsWith('pdfjs/') && (!key.startsWith('wasm/') || engineKeys.has(key));

function isImmutableBuildKey(key: string) {
    return key.startsWith(enginePrefix) || (key.startsWith('_nuxt/') && !key.startsWith('_nuxt/builds/'));
}

function mirrorObjectHeaders(key: string, immutable = isImmutableBuildKey(key)) {
    const encoding = storedEncoding(key);
    return {
        'content-type': contentType(key),
        'cache-control': immutable ? BROWSER_WASM_IMMUTABLE_CACHE : revalidate,
        ...(encoding ? { 'content-encoding': encoding } : {}),
    };
}

/**
 * Assets the public host must serve byte-exact before the home page switches: every WebAssembly binary with the
 * engine factory module that instantiates it (a module beside another build's binary cannot run), and the app's
 * hashed bundles.
 */
export function publicVerificationAssets<TAsset extends Pick<IAsset, 'key'>>(assets: readonly TAsset[]) {
    return assets.filter(({ key }) => isImmutableBuildKey(key) || key.endsWith('.wasm'));
}

/**
 * Uploads a build's files beside the ones already published, which tabs opened earlier may still request, checks
 * that the public host serves them, and only then switches the home page to the build.
 */
export async function publishBuild<TAsset extends Pick<IAsset, 'key'>>(
    assets: readonly TAsset[],
    {
        upload,
        verify,
        publishIndex,
    }: {
        upload: (asset: TAsset) => Promise<void>;
        verify: (asset: TAsset) => Promise<void>;
        publishIndex: (index: TAsset) => Promise<void>;
    },
) {
    const index = assets.find((asset) => asset.key === 'index.html');
    if (!index) {
        throw new Error('Static output is missing index.html.');
    }
    const files = assets.filter((asset) => asset !== index);
    await batches(
        files.filter(({ key }) => isImmutableBuildKey(key)),
        upload,
    );
    await batches(
        files.filter(({ key }) => !isImmutableBuildKey(key)),
        upload,
    );
    await batches(publicVerificationAssets(files), verify);
    await publishIndex(index);
}

async function publicResponse(url: string) {
    const response = await fetch(url, {
        signal: AbortSignal.timeout(120_000),
        cache: 'no-store',
        redirect: 'error',
    }).catch((error: unknown) => {
        throw new Error(`Mirror verification ${url}: ${getCliErrorMessage(error)}`, { cause: error });
    });
    if (!response.ok) {
        await discard(response);
        throw new Error(`Mirror verification ${url}: HTTP ${response.status}`);
    }
    return response;
}

async function publicBytes(url: string) {
    return Buffer.from(await (await publicResponse(url)).arrayBuffer());
}

const assetDigest = v.pipe(v.string(), v.regex(/^[a-f0-9]{64}$/u));
const receiptSchema = v.object({
    index_sha256: assetDigest,
    dependencies: v.array(v.object({ key: v.string(), sha256: assetDigest })),
});

function indexSnapshotKey(sha256: string) {
    return `mirror-cohorts/index/${sha256}.html`;
}

export function createMirrorPublisher(s3: ReturnType<typeof storage>, bucket: string, url: string) {
    const get = async (key: string) => {
        const response = await s3('GET', `${bucket}/${key}`);
        return response.status === 404 ? null : Buffer.from(await response.arrayBuffer());
    };
    const verifyBytes = async (response: Response, asset: Pick<IAsset, 'key' | 'sha256'>, immutable: boolean) => {
        const bytes = Buffer.from(await response.arrayBuffer());
        const required = mirrorObjectHeaders(asset.key, immutable);
        if (
            digest(bytes) !== asset.sha256 ||
            response.headers.get('content-encoding') !== storedEncoding(asset.key) ||
            Object.entries(required).some(([header, value]) => response.headers.get(header) !== value)
        ) {
            throw new Error(`Mirror object differs in decoded bytes or headers: ${asset.key}`);
        }
    };
    const verify = async (asset: Pick<IAsset, 'key' | 'sha256'>) =>
        verifyBytes(await publicResponse(`${url}/${asset.key === 'index.html' ? '' : asset.key}`), asset, isImmutableBuildKey(asset.key));

    const put = async ({ key, body, sha256 }: IAsset, immutable = isImmutableBuildKey(key)) => {
        const headers = mirrorObjectHeaders(key, immutable);
        const objectKey = `${bucket}/${key}`;
        if (immutable) {
            const existing = await s3('GET', objectKey);
            if (existing.ok) {
                await verifyBytes(existing, { key, sha256 }, true);
                return;
            }
            await discard(existing);
        }
        const response = await s3('PUT', objectKey, {
            body: storedEncoding(key) ? gzipSync(body, { level: 9 }) : body,
            headers: {
                ...headers,
                'x-amz-acl': 'public-read',
                'x-amz-meta-sha256': sha256,
                ...(immutable ? { 'if-none-match': '*' } : {}),
            },
        });
        await discard(response);
        if (immutable && [409, 412].includes(response.status)) {
            const occupied = await s3('GET', objectKey);
            if (!occupied.ok) {
                await discard(occupied);
                throw new Error(`Immutable PUT conflicted and the object is missing: ${key}`);
            }
            await verifyBytes(occupied, { key, sha256 }, true);
        } else if (!response.ok) {
            throw new Error(`Upload failed: ${key}`);
        }
    };

    const switchIndex = async (index: IAsset, previous: Buffer<ArrayBuffer> | null) => {
        try {
            await put(index);
            await verify(index);
        } catch (error) {
            try {
                if (previous) {
                    const prior = { key: 'index.html', body: previous, sha256: digest(previous) };
                    await put(prior);
                    await verify(prior);
                } else {
                    await discard(await s3('DELETE', `${bucket}/index.html`));
                }
            } catch (restoreError) {
                throw new Error(
                    `Index update failed: ${getCliErrorMessage(error)}. Restoration failed: ${getCliErrorMessage(restoreError)}.`,
                    { cause: restoreError },
                );
            }
            throw error;
        }
    };

    return {
        get,
        put,
        verify,
        publishIndex: async (index: IAsset, dependencies: readonly IAsset[], metadata: Record<string, unknown>) => {
            const previous = await get('index.html');
            const previousSha256 = previous ? digest(previous) : null;
            if (previous && previousSha256) {
                await put({ key: indexSnapshotKey(previousSha256), body: previous, sha256: previousSha256 }, true);
            }
            await put({ ...index, key: indexSnapshotKey(index.sha256) }, true);
            const receipt = Buffer.from(
                JSON.stringify({
                    ...metadata,
                    index_sha256: index.sha256,
                    previous_index_sha256: previousSha256,
                    dependencies: dependencies.map(({ key, sha256 }) => ({ key, sha256 })).sort((a, b) => a.key.localeCompare(b.key)),
                }),
            );
            const receiptSha256 = digest(receipt);
            await put({ key: `mirror-cohorts/${receiptSha256}.json`, body: receipt, sha256: receiptSha256 }, true);
            await switchIndex(index, previous);
            return receiptSha256;
        },
        rollback: async (receiptSha256: string) => {
            const receipt = await get(`mirror-cohorts/${receiptSha256}.json`);
            if (!receipt || digest(receipt) !== receiptSha256) {
                throw new Error('Mirror rollback receipt is missing or corrupt.');
            }
            const { index_sha256: sha256, dependencies } = v.parse(receiptSchema, JSON.parse(receipt.toString()));
            const body = await get(indexSnapshotKey(sha256));
            if (!body || digest(body) !== sha256) {
                throw new Error('Mirror rollback index is missing or corrupt.');
            }
            await batches(dependencies, verify);
            await switchIndex({ key: 'index.html', body, sha256 }, await get('index.html'));
        },
    };
}

async function deploy() {
    const args = process.argv.slice(2);
    if (args.includes('--help')) {
        console.log(
            'Usage: pnpm deploy:web:yandex:prod [--bucket=web-evb-viewer] [--rollback=<receipt-sha256>]\nCredentials: .env.yandex.local or YANDEX_S3_ACCESS_KEY_ID / YANDEX_S3_SECRET_KEY. Requires gh, pnpm and a successful CI run for HEAD.',
        );
        return;
    }
    const buckets = args.filter((arg) => arg.startsWith('--bucket='));
    const rollbacks = args.filter((arg) => arg.startsWith('--rollback='));
    if (args.length !== buckets.length + rollbacks.length || buckets.length > 1 || rollbacks.length > 1) {
        throw new Error('Unsupported arguments. Use --help.');
    }
    const bucket = buckets[0]?.slice('--bucket='.length) ?? 'web-evb-viewer';
    const rollback = rollbacks[0] && v.parse(assetDigest, rollbacks[0].slice('--rollback='.length));
    if (!/^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$/u.test(bucket)) {
        throw new Error('Use a bucket name of 3–63 lowercase letters, digits and hyphens, with no dots.');
    }
    let local: NodeJS.ProcessEnv = {};
    try {
        local = parseEnv(await readFile(path.join(projectRoot, '.env.yandex.local'), 'utf8'));
    } catch (error) {
        if (!(error instanceof Error && 'code' in error && error.code === 'ENOENT')) {
            throw error;
        }
    }
    const s3 = storage({
        ...local,
        ...process.env,
    });
    const url = `https://${bucket}.website.yandexcloud.net`;
    const publisher = createMirrorPublisher(s3, bucket, url);
    const releaseLock = await acquireProductionDeployLock({ env: process.env, projectId: `yandex:${bucket}` });
    async function readMirrorIdentity() {
        const manifest = await publisher.get('mirror-manifest.json');
        if (!manifest || v.parse(v.object({ bucket: v.string() }), JSON.parse(manifest.toString())).bucket !== bucket) {
            throw new Error('Existing bucket is not a Viewer mirror; refusing to change it.');
        }
        return manifest;
    }
    if (rollback) {
        try {
            await readMirrorIdentity();
            await publisher.rollback(rollback);
            console.log(`Yandex mirror restored from ${rollback}: ${url}/`);
        } finally {
            await releaseLock();
        }
        return;
    }
    if (command('git', ['status', '--porcelain'])) {
        await releaseLock();
        throw new Error('Commit or preserve working changes before deploying.');
    }
    const sha = command('git', ['rev-parse', 'HEAD']);
    const version = resolveViewerAppVersion(projectRoot);
    const scratchParent = path.join(projectRoot, '.devkit');
    await mkdir(scratchParent, { recursive: true });
    const scratch = await mkdtemp(path.join(scratchParent, 'yandex-build-'));
    try {
        const archive = path.join(scratch, 'source.tar');
        const source = path.join(scratch, 'source');
        await mkdir(source);
        command('git', ['archive', '--output', archive, sha]);
        command('tar', ['-xf', archive, '-C', source]);
        await sanitizeSource(source);
        const { producer } = await promoteCiBrowserWasm(projectRoot, source);
        const env: NodeJS.ProcessEnv = {
            ...pick(process.env, [
                'PATH',
                'HOME',
                'TMPDIR',
                'TMP',
                'TEMP',
                'CI',
                'LANG',
                'LC_ALL',
                'TZ',
                'HTTP_PROXY',
                'HTTPS_PROXY',
                'ALL_PROXY',
                'NO_PROXY',
                'http_proxy',
                'https_proxy',
                'all_proxy',
                'no_proxy',
                'SSL_CERT_FILE',
                'SSL_CERT_DIR',
                'NODE_EXTRA_CA_CERTS',
            ]),
            VERCEL: '1',
            NODE_ENV: 'production',
            EVB_APP_VERSION: version,
            NUXT_PUBLIC_SITE_URL: `https://${bucket}.website.yandexcloud.net`,
            NUXT_PUBLIC_ANALYTICS_ENABLED: '1',
            GITHUB_SHA: sha,
            EVB_CONSUME_WASM_TRANSFER: '1',
            GIT_CEILING_DIRECTORIES: scratch,
            SENTRY_AUTH_TOKEN: '',
            SENTRY_BROWSER_DSN: '',
        };
        console.log(`Building ${version} (${sha}), WASM from CI run ${producer.runId}.`);
        for (const args of [
            ['install', '--frozen-lockfile', '--ignore-scripts'],
            ['exec', 'nuxi', 'prepare'],
            ['run', 'build'],
        ]) {
            execFileSync('pnpm', args, {
                cwd: source,
                env,
                stdio: 'inherit',
            });
        }
        // The staged browser build rewrites its registry to use mirror-relative URLs.
        const modelData = OCR_MODEL_CODES.map((code) => ({
            key: `ocr-models/${EVB_OCR_MODELS_REF}/${getOcrModelSourcePath(code)}.traineddata`,
            url: getOcrModelDownloadUrl(code),
            sha256: OCR_LANGUAGE_MODEL_SHA256[code],
            bytes: OCR_LANGUAGE_MODEL_BYTES[code],
        }));
        const output = path.join(source, '.vercel/output');
        assertTransferredWasmOutput(source, path.join(output, 'static'));
        const config = v.parse(
            v.object({ routes: v.array(v.object({ headers: v.optional(v.record(v.string(), v.string())) })) }),
            JSON.parse(await readFile(path.join(output, 'config.json'), 'utf8')),
        );
        const security = config.routes.find((route) => route.headers?.['Content-Security-Policy'])?.headers;
        const policy = security?.['Content-Security-Policy'];
        const referrer = security?.['Referrer-Policy'];
        if (!policy || !referrer) {
            throw new Error('Build output has no security policy. Refusing to publish.');
        }
        const escape = (value: string) => value.replaceAll('&', '&amp;').replaceAll('"', '&quot;').replaceAll('<', '&lt;');
        // Object Storage cannot emit arbitrary security headers. Preserve the
        // directives HTML supports; frame-ancestors requires an HTTP header.
        const csp = policy
            .split(';')
            .filter((directive) => !directive.trim().startsWith('frame-ancestors'))
            .join(';');
        const securityMetadata = `<meta http-equiv="Content-Security-Policy" content="${escape(csp)}"><meta name="referrer" content="${escape(referrer)}"><meta name="robots" content="noindex, nofollow">`;
        const engineKeys = mirrorWasmKeys(source);
        const assets: IAsset[] = [];
        async function collect(directory: string, prefix = ''): Promise<void> {
            for (const entry of await readdir(directory, { withFileTypes: true })) {
                const key = `${prefix}${entry.name}`;
                const name = path.join(directory, entry.name);
                if (entry.isDirectory()) {
                    await collect(name, `${key}/`);
                } else if (entry.isFile() && isPublishedToMirror(key, engineKeys)) {
                    let body = await readFile(name);
                    if (key.endsWith('.html')) {
                        const html = body.toString();
                        if (!html.includes('<head>')) {
                            throw new Error(`Cannot inject security metadata: ${key} has no <head> tag.`);
                        }
                        body = Buffer.from(html.replace('<head>', () => `<head>${securityMetadata}`));
                    }
                    assets.push({
                        key,
                        body,
                        sha256: digest(body),
                    });
                }
            }
        }
        await collect(path.join(output, 'static'));
        if (!assets.some((asset) => asset.key === 'index.html')) {
            throw new Error('Static output is missing index.html.');
        }
        const exists = await s3('HEAD', bucket);
        if (exists.status === 404) {
            await discard(await s3('PUT', bucket));
            try {
                const claim = JSON.stringify({
                    bucket,
                    claimed_at: new Date().toISOString(),
                });
                await discard(
                    await s3('PUT', `${bucket}/mirror-manifest.json`, {
                        body: claim,
                        headers: {
                            'content-type': 'application/json',
                            'x-amz-acl': 'public-read',
                            'cache-control': 'no-store',
                        },
                    }),
                );
            } catch (error) {
                await discard(await s3('DELETE', bucket));
                throw error;
            }
        } else {
            await readMirrorIdentity();
        }
        const xml =
            '<WebsiteConfiguration xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><IndexDocument><Suffix>index.html</Suffix></IndexDocument><RoutingRules><RoutingRule><Condition><KeyPrefixEquals>workspace</KeyPrefixEquals></Condition><Redirect><ReplaceKeyWith></ReplaceKeyWith><HttpRedirectCode>302</HttpRedirectCode><Protocol>https</Protocol></Redirect></RoutingRule></RoutingRules></WebsiteConfiguration>';
        await discard(
            await s3('PUT', bucket, {
                query: 'website=',
                body: xml,
                headers: { 'content-type': 'application/xml' },
            }),
        );
        await batches(modelData, async (model) => {
            const existing = await s3('HEAD', `${bucket}/${model.key}`);
            if (
                existing.ok &&
                existing.headers.get('x-amz-meta-sha256') === model.sha256 &&
                Number(existing.headers.get('content-length')) === model.bytes
            ) {
                return;
            }
            const body = await publicBytes(model.url);
            if (body.length !== model.bytes || digest(body) !== model.sha256) {
                throw new Error(`OCR model integrity mismatch: ${model.key}`);
            }
            await publisher.put({ ...model, body }, true);
        });
        const metadata = {
            bucket,
            url,
            source_sha: sha,
            version,
            ci_run: Number(producer.runId),
            assets: assets.length,
            ocr_models: modelData.length,
        };
        await publishBuild(assets, {
            upload: (asset) => publisher.put(asset),
            verify: publisher.verify,
            publishIndex: async (index) => {
                const previousManifest = await readMirrorIdentity();
                const body = Buffer.from(`${JSON.stringify({ ...metadata, published_at: new Date().toISOString() }, null, 2)}\n`);
                await publisher.put({ key: 'mirror-manifest.json', body, sha256: digest(body) });
                try {
                    const receipt = await publisher.publishIndex(index, publicVerificationAssets(assets), metadata);
                    console.log(`Yandex rollback receipt: ${receipt}`);
                } catch (error) {
                    await publisher.put({ key: 'mirror-manifest.json', body: previousManifest, sha256: digest(previousManifest) });
                    throw error;
                }
            },
        });
        console.log(`Yandex mirror verified: ${url}/`);
    } finally {
        await rm(scratch, {
            recursive: true,
            force: true,
        });
        await releaseLock();
    }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    deploy().catch((error) => {
        console.error(getCliErrorMessage(error));
        process.exitCode = 1;
    });
}
