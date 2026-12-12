import { createHash, createHmac } from 'node:crypto';

const EMPTY_SHA256 = 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855';
const DEFAULT_REQUEST_TIMEOUT_MS = 2 * 60_000;
const DEFAULT_SOCKET_TIMEOUT_MS = 60_000;

/** @typedef {{httpStatusCode?: number | undefined}} IS3ResponseMetadata */
/** @typedef {{Bucket: string, Key: string}} IHeadObjectInput */
/** @typedef {{Bucket: string, Key: string}} IGetObjectInput */
/** @typedef {{Bucket: string, Key: string, Body?: string | Uint8Array | Buffer | undefined, ContentLength?: number | undefined, ContentType?: string | undefined, ContentMD5?: string | undefined, CacheControl?: string | undefined, Metadata?: Record<string, string> | undefined, IfNoneMatch?: string | undefined, IfMatch?: string | undefined}} IPutObjectInput */
/** @typedef {{Bucket: string, Key: string, IfMatch?: string | undefined}} IDeleteObjectInput */
/** @typedef {{Bucket: string, Delete: {Objects: Array<{Key: string}>, Quiet?: boolean | undefined}}} IDeleteObjectsInput */
/** @typedef {{Bucket: string, Prefix?: string | undefined, ContinuationToken?: string | undefined, MaxKeys?: number | undefined}} IListObjectsV2Input */
/** @typedef {{Bucket: string, Key: string, ContentType?: string | undefined, CacheControl?: string | undefined, Metadata?: Record<string, string> | undefined}} ICreateMultipartUploadInput */
/** @typedef {{Bucket: string, Key: string, UploadId: string, PartNumber: number, Body: Uint8Array | Buffer | string, ContentLength?: number | undefined, ContentMD5?: string | undefined}} IUploadPartInput */
/** @typedef {{Bucket: string, Key: string, UploadId: string, MultipartUpload?: {Parts?: Array<{ETag?: string | undefined, PartNumber?: number | undefined}> | undefined} | undefined, IfNoneMatch?: string | undefined}} ICompleteMultipartUploadInput */
/** @typedef {{Bucket: string, Key: string, UploadId: string}} IAbortMultipartUploadInput */

/** @typedef {{Key?: string | undefined, ETag?: string | undefined, Size?: number | undefined}} IListObjectEntry */
/** @typedef {{Contents?: IListObjectEntry[] | undefined, NextContinuationToken?: string | undefined, IsTruncated?: boolean | undefined, $metadata: IS3ResponseMetadata}} IListObjectsV2Output */
/** @typedef {{Key?: string | undefined, Code?: string | undefined, Message?: string | undefined}} IDeleteErrorEntry */
/** @typedef {{Errors?: IDeleteErrorEntry[] | undefined, $metadata: IS3ResponseMetadata}} IDeleteObjectsOutput */
/** @typedef {{ContentLength?: number | undefined, ETag?: string | undefined, Metadata?: Record<string, string> | undefined, $metadata: IS3ResponseMetadata}} IHeadObjectOutput */
/** @typedef {{[Symbol.asyncIterator]: () => AsyncGenerator<Uint8Array, void, unknown>, transformToByteArray: () => Promise<Uint8Array>, transformToString: (encoding?: BufferEncoding) => Promise<string>}} IS3ResponseBody */
/** @typedef {{Body?: IS3ResponseBody | undefined, ContentLength?: number | undefined, ETag?: string | undefined, Metadata?: Record<string, string> | undefined, $metadata: IS3ResponseMetadata}} IGetObjectOutput */
/** @typedef {{ETag?: string | undefined, $metadata: IS3ResponseMetadata}} IPutObjectOutput */
/** @typedef {{UploadId?: string | undefined, $metadata: IS3ResponseMetadata}} ICreateMultipartUploadOutput */
/** @typedef {{ETag?: string | undefined, $metadata: IS3ResponseMetadata}} IUploadPartOutput */
/** @typedef {{ETag?: string | undefined, $metadata: IS3ResponseMetadata}} ICompleteMultipartUploadOutput */
/** @typedef {{$metadata: IS3ResponseMetadata}} IBasicS3Output */

/** @typedef {{accessKeyId: string, secretAccessKey: string, sessionToken?: string | undefined}} IS3Credentials */
/** @typedef {{connectionTimeout?: number | undefined, socketTimeout?: number | undefined, requestTimeout?: number | undefined, throwOnRequestTimeout?: boolean | undefined}} IS3RequestHandlerOptions */
/** @typedef {{endpoint: string, region?: string | undefined, credentials: IS3Credentials, requestHandler?: IS3RequestHandlerOptions | undefined, fetchFn?: typeof fetch | undefined, now?: (() => Date) | undefined}} IS3ClientOptions */

export class HeadObjectCommand {
    /** @param {IHeadObjectInput} input */
    constructor(input) {
        this.input = input;
    }
}

export class GetObjectCommand {
    /** @param {IGetObjectInput} input */
    constructor(input) {
        this.input = input;
    }
}

export class PutObjectCommand {
    /** @param {IPutObjectInput} input */
    constructor(input) {
        this.input = input;
    }
}

export class DeleteObjectCommand {
    /** @param {IDeleteObjectInput} input */
    constructor(input) {
        this.input = input;
    }
}

export class DeleteObjectsCommand {
    /** @param {IDeleteObjectsInput} input */
    constructor(input) {
        this.input = input;
    }
}

export class ListObjectsV2Command {
    /** @param {IListObjectsV2Input} input */
    constructor(input) {
        this.input = input;
    }
}

export class CreateMultipartUploadCommand {
    /** @param {ICreateMultipartUploadInput} input */
    constructor(input) {
        this.input = input;
    }
}

export class UploadPartCommand {
    /** @param {IUploadPartInput} input */
    constructor(input) {
        this.input = input;
    }
}

export class CompleteMultipartUploadCommand {
    /** @param {ICompleteMultipartUploadInput} input */
    constructor(input) {
        this.input = input;
    }
}

export class AbortMultipartUploadCommand {
    /** @param {IAbortMultipartUploadInput} input */
    constructor(input) {
        this.input = input;
    }
}

/** @typedef {HeadObjectCommand | GetObjectCommand | PutObjectCommand | DeleteObjectCommand | DeleteObjectsCommand | ListObjectsV2Command | CreateMultipartUploadCommand | UploadPartCommand | CompleteMultipartUploadCommand | AbortMultipartUploadCommand} TS3Command */

/** @param {string} value @returns {string} */
export function encodeRfc3986(value) {
    return encodeURIComponent(value).replace(/[!'()*]/gu, (character) => `%${character.charCodeAt(0).toString(16).toUpperCase()}`);
}

/** @param {string} key @returns {string} */
function encodeS3Key(key) {
    return key.split('/').map(encodeRfc3986).join('/');
}

/** @param {string} value @returns {string} */
function escapeXml(value) {
    return value.replace(/&/gu, '&amp;').replace(/</gu, '&lt;').replace(/>/gu, '&gt;').replace(/"/gu, '&quot;').replace(/'/gu, '&apos;');
}

/** @param {string} value @returns {string} */
function unescapeXml(value) {
    return value
        .replace(/&#x([0-9a-fA-F]+);/gu, (_, hex) => String.fromCodePoint(Number.parseInt(hex, 16)))
        .replace(/&#(\d+);/gu, (_, decimal) => String.fromCodePoint(Number.parseInt(decimal, 10)))
        .replace(/&quot;/gu, '"')
        .replace(/&apos;/gu, "'")
        .replace(/&lt;/gu, '<')
        .replace(/&gt;/gu, '>')
        .replace(/&amp;/gu, '&');
}

/** @param {string} xml @param {string} tagName @returns {string | undefined} */
function extractXmlTag(xml, tagName) {
    const pattern = new RegExp(`<(?:[\\w-]+:)?${tagName}(?:\\s[^>]*)?>([\\s\\S]*?)</(?:[\\w-]+:)?${tagName}>`, 'u');
    const match = pattern.exec(xml);
    return match?.[1] === undefined ? undefined : unescapeXml(match[1]);
}

/** @param {string} xml @param {string} tagName @returns {string[]} */
function extractXmlBlocks(xml, tagName) {
    const pattern = new RegExp(`<(?:[\\w-]+:)?${tagName}(?:\\s[^>]*)?>([\\s\\S]*?)</(?:[\\w-]+:)?${tagName}>`, 'gu');
    /** @type {string[]} */
    const blocks = [];
    for (const match of xml.matchAll(pattern)) {
        if (match[1] !== undefined) {
            blocks.push(match[1]);
        }
    }
    return blocks;
}

/** @param {string} xml @returns {{code?: string | undefined, message?: string | undefined} | null} */
export function parseS3ErrorXml(xml) {
    const errorBlock = extractXmlTag(xml, 'Error');
    if (errorBlock === undefined) {
        return null;
    }
    const rawErrorBlock = /<(?:[\w-]+:)?Error(?:\s[^>]*)?>([\s\S]*?)<\/(?:[\w-]+:)?Error>/u.exec(xml)?.[1] ?? '';
    return {
        code: extractXmlTag(rawErrorBlock, 'Code'),
        message: extractXmlTag(rawErrorBlock, 'Message'),
    };
}

/** @param {string} xml @returns {Omit<IListObjectsV2Output, '$metadata'>} */
export function parseListObjectsV2Xml(xml) {
    if (!/<(?:[\w-]+:)?ListBucketResult(?:\s|>)/u.test(xml)) {
        throw new Error('Invalid S3 ListObjectsV2 XML response: missing <ListBucketResult>');
    }
    const contents = extractXmlBlocks(xml, 'Contents').map((block) => {
        const rawSize = extractXmlTag(block, 'Size');
        const size = rawSize !== undefined && /^\d+$/u.test(rawSize) ? Number(rawSize) : undefined;
        return {
            Key: extractXmlTag(block, 'Key'),
            ETag: extractXmlTag(block, 'ETag'),
            ...(size === undefined ? {} : { Size: size }),
        };
    });
    const isTruncatedRaw = extractXmlTag(xml, 'IsTruncated');
    const isTruncated = isTruncatedRaw === 'true';
    const nextContinuationToken = extractXmlTag(xml, 'NextContinuationToken');
    if (isTruncated && !nextContinuationToken) {
        throw new Error('Invalid S3 ListObjectsV2 XML response: IsTruncated=true without <NextContinuationToken>');
    }
    return {
        Contents: contents,
        IsTruncated: isTruncated,
        ...(nextContinuationToken ? { NextContinuationToken: nextContinuationToken } : {}),
    };
}

/** @param {string} xml @returns {Omit<ICreateMultipartUploadOutput, '$metadata'>} */
export function parseCreateMultipartUploadXml(xml) {
    return {
        UploadId: extractXmlTag(xml, 'UploadId'),
    };
}

/** @param {string} xml @returns {Omit<ICompleteMultipartUploadOutput, '$metadata'>} */
export function parseCompleteMultipartUploadXml(xml) {
    return {
        ETag: extractXmlTag(xml, 'ETag'),
    };
}

/** @param {string} xml @returns {Omit<IDeleteObjectsOutput, '$metadata'>} */
export function parseDeleteObjectsXml(xml) {
    if (!/<(?:[\w-]+:)?DeleteResult(?:\s|>|\/)/u.test(xml)) {
        throw new Error('Invalid S3 DeleteObjects XML response: missing <DeleteResult>');
    }
    const errors = extractXmlBlocks(xml, 'Error').map((block) => ({
        Key: extractXmlTag(block, 'Key'),
        Code: extractXmlTag(block, 'Code'),
        Message: extractXmlTag(block, 'Message'),
    }));
    return {
        Errors: errors,
    };
}

/** @param {{Objects: Array<{Key: string}>, Quiet?: boolean | undefined}} deleteInput @returns {string} */
export function buildDeleteObjectsXml(deleteInput) {
    const quietElement = deleteInput.Quiet ? '<Quiet>true</Quiet>' : '';
    const objectElements = deleteInput.Objects.map(({ Key }) => `<Object><Key>${escapeXml(Key)}</Key></Object>`).join('');
    return `<?xml version="1.0" encoding="UTF-8"?><Delete xmlns="http://s3.amazonaws.com/doc/2006-03-01/">${quietElement}${objectElements}</Delete>`;
}

/** @param {Array<{ETag?: string | undefined, PartNumber?: number | undefined}>} parts @returns {string} */
export function buildCompleteMultipartUploadXml(parts) {
    const partElements = parts
        .map((part) => `<Part><PartNumber>${String(part.PartNumber ?? '')}</PartNumber><ETag>${escapeXml(part.ETag ?? '')}</ETag></Part>`)
        .join('');
    return `<?xml version="1.0" encoding="UTF-8"?><CompleteMultipartUpload xmlns="http://s3.amazonaws.com/doc/2006-03-01/">${partElements}</CompleteMultipartUpload>`;
}

/** @param {string | Uint8Array | Buffer} data @returns {string} */
function sha256Hex(data) {
    return createHash('sha256').update(data).digest('hex');
}

/** @param {Buffer | string} key @param {string} data @returns {Buffer} */
function hmacSha256(key, data) {
    return createHmac('sha256', key).update(data).digest();
}

/** @param {string | Uint8Array | Buffer | undefined} body @returns {Buffer} */
function toBodyBuffer(body) {
    if (body === undefined) {
        return Buffer.alloc(0);
    }
    if (Buffer.isBuffer(body)) {
        return body;
    }
    if (typeof body === 'string') {
        return Buffer.from(body, 'utf8');
    }
    return Buffer.from(body.buffer, body.byteOffset, body.byteLength);
}

/** @param {Headers} headers @returns {Record<string, string>} */
function extractUserMetadata(headers) {
    /** @type {Record<string, string>} */
    const metadata = {};
    for (const [name, value] of headers.entries()) {
        if (name.startsWith('x-amz-meta-')) {
            metadata[name.slice('x-amz-meta-'.length)] = value;
        }
    }
    return metadata;
}

/** @param {string} message @returns {Error} */
function createTimeoutError(message) {
    const error = new Error(message);
    error.name = 'TimeoutError';
    return error;
}

/** @param {unknown} error @returns {unknown} */
function normalizeNetworkError(error) {
    if (error instanceof Error && error.cause && typeof error.cause === 'object' && 'code' in error.cause) {
        const code = /** @type {{code?: unknown}} */ (error.cause).code;
        if (typeof code === 'string' && !('code' in error)) {
            return Object.assign(error, { code });
        }
    }
    return error;
}

/**
 * Signs an S3 HTTP request using AWS Signature Version 4 (path-style URL).
 *
 * @param {{
 *   endpoint: string,
 *   region: string,
 *   credentials: IS3Credentials,
 *   method: string,
 *   bucket: string,
 *   key?: string | undefined,
 *   query?: Array<[string, string]> | undefined,
 *   headers?: Record<string, string> | undefined,
 *   body?: Buffer | undefined,
 *   date?: Date | undefined,
 * }} params
 * @returns {{url: string, headers: Record<string, string>, canonicalRequest: string, stringToSign: string, authorization: string}}
 */
export function signAwsV4Request({
    endpoint,
    region,
    credentials,
    method,
    bucket,
    key,
    query = [],
    headers = {},
    body = Buffer.alloc(0),
    date = new Date(),
}) {
    const endpointUrl = new URL(endpoint);
    const basePath = endpointUrl.pathname.replace(/\/+$/u, '');
    const canonicalUri =
        key !== undefined && key.length > 0
            ? `${basePath}/${encodeRfc3986(bucket)}/${encodeS3Key(key)}`
            : `${basePath}/${encodeRfc3986(bucket)}`;

    const canonicalQueryString = query
        .map(([name, value]) => /** @type {[string, string]} */ ([encodeRfc3986(name), encodeRfc3986(value)]))
        .sort(([leftName, leftValue], [rightName, rightValue]) =>
            leftName === rightName ? leftValue.localeCompare(rightValue) : leftName.localeCompare(rightName),
        )
        .map(([name, value]) => `${name}=${value}`)
        .join('&');

    const amzDate = date.toISOString().replace(/[:-]|\.\d{3}/gu, '');
    const dateStamp = amzDate.slice(0, 8);
    const payloadHash = body.byteLength === 0 ? EMPTY_SHA256 : sha256Hex(body);

    /** @type {Record<string, string>} */
    const normalizedHeaders = {
        host: endpointUrl.host,
        'x-amz-content-sha256': payloadHash,
        'x-amz-date': amzDate,
    };
    if (credentials.sessionToken) {
        normalizedHeaders['x-amz-security-token'] = credentials.sessionToken.trim();
    }
    for (const [rawName, rawValue] of Object.entries(headers)) {
        const name = rawName.toLowerCase();
        const value = rawValue.trim().replace(/\s+/gu, ' ');
        normalizedHeaders[name] = value;
    }

    const sortedHeaderNames = Object.keys(normalizedHeaders).sort();
    const canonicalHeaders = sortedHeaderNames.map((name) => `${name}:${normalizedHeaders[name] ?? ''}\n`).join('');
    const signedHeaders = sortedHeaderNames.join(';');

    const canonicalRequest = [method, canonicalUri, canonicalQueryString, canonicalHeaders, signedHeaders, payloadHash].join('\n');
    const credentialScope = `${dateStamp}/${region}/s3/aws4_request`;
    const stringToSign = ['AWS4-HMAC-SHA256', amzDate, credentialScope, sha256Hex(canonicalRequest)].join('\n');

    const kDate = hmacSha256(`AWS4${credentials.secretAccessKey}`, dateStamp);
    const kRegion = hmacSha256(kDate, region);
    const kService = hmacSha256(kRegion, 's3');
    const kSigning = hmacSha256(kService, 'aws4_request');
    const signature = createHmac('sha256', kSigning).update(stringToSign).digest('hex');

    const authorization = `AWS4-HMAC-SHA256 Credential=${credentials.accessKeyId}/${credentialScope}, SignedHeaders=${signedHeaders}, Signature=${signature}`;

    /** @type {Record<string, string>} */
    const requestHeaders = {};
    for (const [name, value] of Object.entries(normalizedHeaders)) {
        if (name !== 'host') {
            requestHeaders[name] = value;
        }
    }
    requestHeaders.authorization = authorization;

    const url = `${endpointUrl.origin}${canonicalUri}${canonicalQueryString ? `?${canonicalQueryString}` : ''}`;
    return {
        url,
        headers: requestHeaders,
        canonicalRequest,
        stringToSign,
        authorization,
    };
}

/**
 * Wraps a Fetch Response body with BOTH a total request deadline (inherited from
 * the request AbortController) and a per-chunk idle timeout, preventing silent
 * TCP stream stalls after HTTP 200 headers arrive.
 *
 * @param {Response} response
 * @param {{controller: AbortController, totalTimer: ReturnType<typeof setTimeout>, idleTimeoutMs: number, label: string}} guard
 * @returns {IS3ResponseBody}
 */
function createTimedMirrorBody(response, { controller, totalTimer, idleTimeoutMs, label }) {
    let consumed = false;

    async function* iterateChunks() {
        if (consumed) {
            throw new Error(`Mirror response body already consumed for ${label}`);
        }
        consumed = true;
        if (!response.body) {
            clearTimeout(totalTimer);
            return;
        }
        const reader = response.body.getReader();
        const onAbort = () => {
            void reader.cancel().catch(() => {});
        };
        controller.signal.addEventListener('abort', onAbort, { once: true });
        try {
            while (true) {
                if (controller.signal.aborted) {
                    throw controller.signal.reason instanceof Error
                        ? controller.signal.reason
                        : createTimeoutError(`${label} timed out while reading body`);
                }
                /** @type {ReturnType<typeof setTimeout> | undefined} */
                let idleTimer;
                /** @type {() => void} */
                let rejectOnAbort = () => {};
                const abortRace = new Promise((_, reject) => {
                    rejectOnAbort = () => {
                        reject(
                            controller.signal.reason instanceof Error
                                ? controller.signal.reason
                                : createTimeoutError(`${label} timed out while reading body`),
                        );
                    };
                    controller.signal.addEventListener('abort', rejectOnAbort, { once: true });
                });
                const readPromise = reader.read();
                if (idleTimeoutMs > 0 && Number.isFinite(idleTimeoutMs)) {
                    idleTimer = setTimeout(() => {
                        controller.abort(createTimeoutError(`${label} stalled for ${idleTimeoutMs}ms without body data`));
                    }, idleTimeoutMs);
                    idleTimer.unref?.();
                }
                let result;
                try {
                    result = /** @type {ReadableStreamReadResult<Uint8Array>} */ (await Promise.race([readPromise, abortRace]));
                } catch (error) {
                    readPromise.catch(() => {});
                    throw error;
                } finally {
                    if (idleTimer !== undefined) {
                        clearTimeout(idleTimer);
                    }
                    controller.signal.removeEventListener('abort', rejectOnAbort);
                }
                if (result.done) {
                    break;
                }
                if (result.value !== undefined) {
                    yield result.value;
                }
            }
        } catch (error) {
            await reader.cancel().catch(() => {});
            if (controller.signal.aborted && controller.signal.reason instanceof Error) {
                throw controller.signal.reason;
            }
            throw normalizeNetworkError(error);
        } finally {
            controller.signal.removeEventListener('abort', onAbort);
            clearTimeout(totalTimer);
            reader.releaseLock();
        }
    }

    async function transformToByteArray() {
        /** @type {Buffer[]} */
        const chunks = [];
        for await (const chunk of iterateChunks()) {
            chunks.push(Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength));
        }
        return Buffer.concat(chunks);
    }

    /** @param {BufferEncoding} [encoding] */
    async function transformToString(encoding = 'utf8') {
        const bytes = await transformToByteArray();
        return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString(encoding);
    }

    return {
        [Symbol.asyncIterator]: iterateChunks,
        transformToByteArray,
        transformToString,
    };
}

export class S3Client {
    /** @param {IS3ClientOptions} options */
    constructor({ endpoint, region = 'ru-central1', credentials, requestHandler, fetchFn = fetch, now = () => new Date() }) {
        this.endpoint = endpoint;
        this.region = region;
        this.credentials = credentials;
        this.requestTimeoutMs = requestHandler?.requestTimeout ?? DEFAULT_REQUEST_TIMEOUT_MS;
        this.socketTimeoutMs = requestHandler?.socketTimeout ?? DEFAULT_SOCKET_TIMEOUT_MS;
        this.connectionTimeoutMs = requestHandler?.connectionTimeout ?? 0;
        this.fetchFn = fetchFn;
        this.now = now;
    }

    /**
     * @param {{
     *   method: string,
     *   bucket: string,
     *   key?: string | undefined,
     *   query?: Array<[string, string]> | undefined,
     *   headers?: Record<string, string> | undefined,
     *   body?: Buffer | undefined,
     *   streamBody?: boolean | undefined,
     * }} request
     * @returns {Promise<{response: Response, bodyText: string, timedBody?: IS3ResponseBody | undefined}>}
     */
    async #execute({ method, bucket, key, query, headers, body = Buffer.alloc(0), streamBody = false }) {
        const label = `S3 ${method} ${bucket}${key ? `/${key}` : ''}`;
        const signed = signAwsV4Request({
            endpoint: this.endpoint,
            region: this.region,
            credentials: this.credentials,
            method,
            bucket,
            key,
            query,
            headers,
            body,
            date: this.now(),
        });

        const controller = new AbortController();
        const totalTimer = setTimeout(() => {
            controller.abort(createTimeoutError(`${label} timed out after ${this.requestTimeoutMs}ms`));
        }, this.requestTimeoutMs);
        totalTimer.unref?.();
        /** @type {ReturnType<typeof setTimeout> | undefined} */
        let connectTimer;
        if (this.connectionTimeoutMs > 0 && body.length === 0 && this.connectionTimeoutMs < this.requestTimeoutMs) {
            connectTimer = setTimeout(() => {
                controller.abort(createTimeoutError(`${label} connection timed out after ${this.connectionTimeoutMs}ms`));
            }, this.connectionTimeoutMs);
            connectTimer.unref?.();
        }

        let handedOffTimer = false;
        try {
            /** @type {RequestInit} */
            const init = {
                method,
                headers: signed.headers,
                signal: controller.signal,
                redirect: 'error',
            };
            if (method !== 'GET' && method !== 'HEAD') {
                init.body = new Uint8Array(body);
            }
            const response = await this.fetchFn(signed.url, init);
            if (connectTimer !== undefined) {
                clearTimeout(connectTimer);
                connectTimer = undefined;
            }
            if (!response.ok) {
                const errorText = method === 'HEAD' ? '' : await response.text().catch(() => '');
                const parsed = errorText ? parseS3ErrorXml(errorText) : null;
                const defaultCode =
                    response.status === 404
                        ? method === 'HEAD'
                            ? 'NotFound'
                            : 'NoSuchKey'
                        : response.status === 409
                          ? 'ConditionalRequestConflict'
                          : response.status === 412
                            ? 'PreconditionFailed'
                            : 'S3ServiceError';
                const code = parsed?.code || defaultCode;
                const message = parsed?.message ? `${code}: ${parsed.message}` : `${label} failed with HTTP ${response.status} (${code})`;
                const error = Object.assign(new Error(message), {
                    name: code,
                    code,
                    $metadata: { httpStatusCode: response.status },
                });
                throw error;
            }

            if (streamBody) {
                handedOffTimer = true;
                const timedBody = createTimedMirrorBody(response, {
                    controller,
                    totalTimer,
                    idleTimeoutMs: this.socketTimeoutMs,
                    label,
                });
                return { response, bodyText: '', timedBody };
            }

            const bodyText = method === 'HEAD' ? '' : await response.text();
            return { response, bodyText };
        } catch (error) {
            if (controller.signal.aborted && controller.signal.reason instanceof Error) {
                throw controller.signal.reason;
            }
            throw normalizeNetworkError(error);
        } finally {
            if (connectTimer !== undefined) {
                clearTimeout(connectTimer);
            }
            if (!handedOffTimer) {
                clearTimeout(totalTimer);
            }
        }
    }

    /** @param {TS3Command} command @returns {Promise<any>} */
    async send(command) {
        if (command instanceof HeadObjectCommand) {
            const { response } = await this.#execute({
                method: 'HEAD',
                bucket: command.input.Bucket,
                key: command.input.Key,
            });
            const rawLength = response.headers.get('content-length');
            const contentLength = rawLength !== null && /^\d+$/u.test(rawLength) ? Number(rawLength) : undefined;
            return {
                ContentLength: contentLength,
                ETag: response.headers.get('etag') ?? undefined,
                Metadata: extractUserMetadata(response.headers),
                $metadata: { httpStatusCode: response.status },
            };
        }

        if (command instanceof GetObjectCommand) {
            const { response, timedBody } = await this.#execute({
                method: 'GET',
                bucket: command.input.Bucket,
                key: command.input.Key,
                streamBody: true,
            });
            const rawLength = response.headers.get('content-length');
            const contentLength = rawLength !== null && /^\d+$/u.test(rawLength) ? Number(rawLength) : undefined;
            return {
                Body: timedBody,
                ContentLength: contentLength,
                ETag: response.headers.get('etag') ?? undefined,
                Metadata: extractUserMetadata(response.headers),
                $metadata: { httpStatusCode: response.status },
            };
        }

        if (command instanceof PutObjectCommand) {
            const body = toBodyBuffer(command.input.Body);
            if (command.input.ContentLength !== undefined && body.byteLength !== command.input.ContentLength) {
                throw new Error(
                    `PutObject ContentLength mismatch for ${command.input.Key}: declared ${command.input.ContentLength}, got ${body.byteLength}`,
                );
            }
            /** @type {Record<string, string>} */
            const headers = {};
            if (command.input.ContentType) {
                headers['content-type'] = command.input.ContentType;
            }
            if (command.input.ContentMD5) {
                headers['content-md5'] = command.input.ContentMD5;
            }
            if (command.input.CacheControl) {
                headers['cache-control'] = command.input.CacheControl;
            }
            if (command.input.IfNoneMatch) {
                headers['if-none-match'] = command.input.IfNoneMatch;
            }
            if (command.input.IfMatch) {
                headers['if-match'] = command.input.IfMatch;
            }
            if (command.input.Metadata) {
                for (const [metaKey, metaValue] of Object.entries(command.input.Metadata)) {
                    headers[`x-amz-meta-${metaKey.toLowerCase()}`] = metaValue;
                }
            }
            const { response } = await this.#execute({
                method: 'PUT',
                bucket: command.input.Bucket,
                key: command.input.Key,
                headers,
                body,
            });
            return {
                ETag: response.headers.get('etag') ?? undefined,
                $metadata: { httpStatusCode: response.status },
            };
        }

        if (command instanceof DeleteObjectCommand) {
            /** @type {Record<string, string>} */
            const headers = {};
            if (command.input.IfMatch) {
                headers['if-match'] = command.input.IfMatch;
            }
            const { response } = await this.#execute({
                method: 'DELETE',
                bucket: command.input.Bucket,
                key: command.input.Key,
                headers,
            });
            return {
                $metadata: { httpStatusCode: response.status },
            };
        }

        if (command instanceof DeleteObjectsCommand) {
            const xml = buildDeleteObjectsXml(command.input.Delete);
            const body = Buffer.from(xml, 'utf8');
            const contentMd5 = createHash('md5').update(body).digest('base64');
            const { response, bodyText } = await this.#execute({
                method: 'POST',
                bucket: command.input.Bucket,
                query: [['delete', '']],
                headers: {
                    'content-type': 'application/xml',
                    'content-md5': contentMd5,
                },
                body,
            });
            return {
                ...parseDeleteObjectsXml(bodyText),
                $metadata: { httpStatusCode: response.status },
            };
        }

        if (command instanceof ListObjectsV2Command) {
            /** @type {Array<[string, string]>} */
            const query = [['list-type', '2']];
            if (command.input.Prefix !== undefined) {
                query.push(['prefix', command.input.Prefix]);
            }
            if (command.input.ContinuationToken !== undefined) {
                query.push(['continuation-token', command.input.ContinuationToken]);
            }
            if (command.input.MaxKeys !== undefined) {
                query.push(['max-keys', String(command.input.MaxKeys)]);
            }
            const { response, bodyText } = await this.#execute({
                method: 'GET',
                bucket: command.input.Bucket,
                query,
            });
            return {
                ...parseListObjectsV2Xml(bodyText),
                $metadata: { httpStatusCode: response.status },
            };
        }

        if (command instanceof CreateMultipartUploadCommand) {
            /** @type {Record<string, string>} */
            const headers = {};
            if (command.input.ContentType) {
                headers['content-type'] = command.input.ContentType;
            }
            if (command.input.CacheControl) {
                headers['cache-control'] = command.input.CacheControl;
            }
            if (command.input.Metadata) {
                for (const [metaKey, metaValue] of Object.entries(command.input.Metadata)) {
                    headers[`x-amz-meta-${metaKey.toLowerCase()}`] = metaValue;
                }
            }
            const { response, bodyText } = await this.#execute({
                method: 'POST',
                bucket: command.input.Bucket,
                key: command.input.Key,
                query: [['uploads', '']],
                headers,
            });
            return {
                ...parseCreateMultipartUploadXml(bodyText),
                $metadata: { httpStatusCode: response.status },
            };
        }

        if (command instanceof UploadPartCommand) {
            const body = toBodyBuffer(command.input.Body);
            if (command.input.ContentLength !== undefined && body.byteLength !== command.input.ContentLength) {
                throw new Error(
                    `UploadPart ContentLength mismatch for ${command.input.Key} part ${command.input.PartNumber}: declared ${command.input.ContentLength}, got ${body.byteLength}`,
                );
            }
            /** @type {Record<string, string>} */
            const headers = {};
            if (command.input.ContentMD5) {
                headers['content-md5'] = command.input.ContentMD5;
            }
            const { response } = await this.#execute({
                method: 'PUT',
                bucket: command.input.Bucket,
                key: command.input.Key,
                query: [
                    ['partNumber', String(command.input.PartNumber)],
                    ['uploadId', command.input.UploadId],
                ],
                headers,
                body,
            });
            return {
                ETag: response.headers.get('etag') ?? undefined,
                $metadata: { httpStatusCode: response.status },
            };
        }

        if (command instanceof CompleteMultipartUploadCommand) {
            const xml = buildCompleteMultipartUploadXml(command.input.MultipartUpload?.Parts ?? []);
            const body = Buffer.from(xml, 'utf8');
            /** @type {Record<string, string>} */
            const headers = { 'content-type': 'application/xml' };
            if (command.input.IfNoneMatch) {
                headers['if-none-match'] = command.input.IfNoneMatch;
            }
            const { response, bodyText } = await this.#execute({
                method: 'POST',
                bucket: command.input.Bucket,
                key: command.input.Key,
                query: [['uploadId', command.input.UploadId]],
                headers,
                body,
            });
            // S3 may return HTTP 200 with an <Error> body when completion fails mid-stream.
            const inlineError = parseS3ErrorXml(bodyText);
            if (inlineError) {
                const code = inlineError.code || 'InternalError';
                const message = inlineError.message ? `${code}: ${inlineError.message}` : `CompleteMultipartUpload failed (${code})`;
                throw Object.assign(new Error(message), {
                    name: code,
                    code,
                    $metadata: { httpStatusCode: 500 },
                });
            }
            return {
                ...parseCompleteMultipartUploadXml(bodyText),
                $metadata: { httpStatusCode: response.status },
            };
        }

        if (command instanceof AbortMultipartUploadCommand) {
            const { response } = await this.#execute({
                method: 'DELETE',
                bucket: command.input.Bucket,
                key: command.input.Key,
                query: [['uploadId', command.input.UploadId]],
            });
            return {
                $metadata: { httpStatusCode: response.status },
            };
        }

        throw new Error(`Unsupported S3 command: ${String(command)}`);
    }
}
