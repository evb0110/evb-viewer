import { createHash } from 'node:crypto';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { afterEach, describe, expect, it } from 'vitest';
import {
    AbortMultipartUploadCommand,
    buildCompleteMultipartUploadXml,
    buildDeleteObjectsXml,
    CompleteMultipartUploadCommand,
    CreateMultipartUploadCommand,
    DeleteObjectCommand,
    DeleteObjectsCommand,
    encodeRfc3986,
    GetObjectCommand,
    HeadObjectCommand,
    ListObjectsV2Command,
    parseCompleteMultipartUploadXml,
    parseCreateMultipartUploadXml,
    parseDeleteObjectsXml,
    parseListObjectsV2Xml,
    parseS3ErrorXml,
    PutObjectCommand,
    S3Client,
    signAwsV4Request,
    UploadPartCommand,
} from '@scripts/release/s3-sigv4-client.mjs';

const credentials = {
    accessKeyId: 'AKIAIOSFODNN7EXAMPLE',
    secretAccessKey: 'wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY',
};

describe('zero-dependency AWS SigV4 S3 client', () => {
    const servers: Array<ReturnType<typeof createServer>> = [];

    afterEach(async () => {
        for (const server of servers.splice(0)) {
            await new Promise<void>((resolve) => server.close(() => resolve()));
        }
    });

    it('encodes RFC 3986 characters and builds deterministic AWS SigV4 signatures', () => {
        expect(encodeRfc3986("a!b'c(d)e*f g")).toBe('a%21b%27c%28d%29e%2Af%20g');

        const signed = signAwsV4Request({
            endpoint: 'https://storage.yandexcloud.net',
            region: 'ru-central1',
            credentials,
            method: 'GET',
            bucket: 'evb-releases',
            key: 'evb-viewer/releases/v1.0.0/EVB Viewer (arm64).dmg',
            query: [
                ['z', '2'],
                ['a', 'hello world!'],
            ],
            headers: {
                'X-Amz-Meta-Sha256': '  abc123  ',
            },
            date: new Date('2026-12-12T03:30:00.000Z'),
        });

        expect(signed.url).toBe(
            'https://storage.yandexcloud.net/evb-releases/evb-viewer/releases/v1.0.0/EVB%20Viewer%20%28arm64%29.dmg?a=hello%20world%21&z=2',
        );
        expect(signed.canonicalRequest).toBe(
            [
                'GET',
                '/evb-releases/evb-viewer/releases/v1.0.0/EVB%20Viewer%20%28arm64%29.dmg',
                'a=hello%20world%21&z=2',
                'host:storage.yandexcloud.net\nx-amz-content-sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\nx-amz-date:20261212T033000Z\nx-amz-meta-sha256:abc123\n',
                'host;x-amz-content-sha256;x-amz-date;x-amz-meta-sha256',
                'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855',
            ].join('\n'),
        );
        expect(signed.authorization).toMatch(
            /^AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE\/20261212\/ru-central1\/s3\/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-meta-sha256, Signature=[a-f0-9]{64}$/u,
        );
        // Fetch derives the wire host header from the URL itself.
        expect(signed.headers.host).toBeUndefined();
        expect(signed.headers.authorization).toBe(signed.authorization);
    });

    it('builds and parses S3 XML payloads including XML entity escaping', () => {
        const deleteXml = buildDeleteObjectsXml({
            Objects: [{ Key: 'evb-viewer/drill/1/a&b<c>.zip' }],
            Quiet: true,
        });
        expect(deleteXml).toContain('<Quiet>true</Quiet>');
        expect(deleteXml).toContain('<Key>evb-viewer/drill/1/a&amp;b&lt;c&gt;.zip</Key>');

        const completeXml = buildCompleteMultipartUploadXml([
            { PartNumber: 1, ETag: '"abc"' },
            { PartNumber: 2, ETag: '"def"' },
        ]);
        expect(completeXml).toContain('<Part><PartNumber>1</PartNumber><ETag>&quot;abc&quot;</ETag></Part>');
        expect(completeXml).toContain('<Part><PartNumber>2</PartNumber><ETag>&quot;def&quot;</ETag></Part>');

        expect(
            parseListObjectsV2Xml(
                '<ListBucketResult><IsTruncated>true</IsTruncated><NextContinuationToken>tok&amp;2</NextContinuationToken>' +
                    '<Contents><Key>a/b&amp;c</Key><ETag>&quot;deadbeef&quot;</ETag><Size>42</Size></Contents></ListBucketResult>',
            ),
        ).toEqual({
            Contents: [{ Key: 'a/b&c', ETag: '"deadbeef"', Size: 42 }],
            IsTruncated: true,
            NextContinuationToken: 'tok&2',
        });

        expect(
            parseCreateMultipartUploadXml('<InitiateMultipartUploadResult><UploadId>up-1</UploadId></InitiateMultipartUploadResult>'),
        ).toEqual({
            UploadId: 'up-1',
        });
        expect(
            parseCompleteMultipartUploadXml(
                '<CompleteMultipartUploadResult><ETag>&quot;abc-2&quot;</ETag></CompleteMultipartUploadResult>',
            ),
        ).toEqual({
            ETag: '"abc-2"',
        });
        expect(
            parseDeleteObjectsXml(
                '<DeleteResult><Error><Key>a&amp;b</Key><Code>AccessDenied</Code><Message>Denied</Message></Error></DeleteResult>',
            ),
        ).toEqual({
            Errors: [{ Key: 'a&b', Code: 'AccessDenied', Message: 'Denied' }],
        });
        expect(parseS3ErrorXml('<Error><Code>NoSuchKey</Code><Message>Missing &lt;key&gt;</Message></Error>')).toEqual({
            code: 'NoSuchKey',
            message: 'Missing <key>',
        });
    });

    it('executes full S3 object, listing, deletion, and multipart commands over HTTP', async () => {
        const objects = new Map<string, { body: Buffer; etag: string; metadata: Record<string, string> }>();
        const uploads = new Map<string, { key: string; metadata: Record<string, string>; parts: Map<number, Buffer> }>();
        const observedDeleteMd5: string[] = [];
        let uploadCounter = 0;

        const server = createServer((req, res) => {
            const chunks: Buffer[] = [];
            req.on('data', (chunk: Buffer) => chunks.push(chunk));
            req.on('end', () => {
                const body = Buffer.concat(chunks);
                const parsedUrl = new URL(req.url ?? '/', 'http://127.0.0.1');
                const pathParts = parsedUrl.pathname.split('/').slice(1).map(decodeURIComponent);
                const key = pathParts.slice(1).join('/');

                expect(req.headers.authorization).toMatch(/^AWS4-HMAC-SHA256 /u);
                expect(req.headers['x-amz-date']).toMatch(/^\d{8}T\d{6}Z$/u);

                if (req.method === 'GET' && parsedUrl.searchParams.get('list-type') === '2') {
                    const prefix = parsedUrl.searchParams.get('prefix') ?? '';
                    const entries = [...objects.entries()]
                        .filter(([k]) => k.startsWith(prefix))
                        .map(
                            ([k, v]) =>
                                `<Contents><Key>${k}</Key><ETag>&quot;${v.etag}&quot;</ETag><Size>${v.body.byteLength}</Size></Contents>`,
                        )
                        .join('');
                    res.writeHead(200, { 'content-type': 'application/xml' });
                    res.end(`<ListBucketResult><IsTruncated>false</IsTruncated>${entries}</ListBucketResult>`);
                    return;
                }

                if (req.method === 'POST' && parsedUrl.searchParams.has('delete')) {
                    const md5 = createHash('md5').update(body).digest('base64');
                    expect(req.headers['content-md5']).toBe(md5);
                    observedDeleteMd5.push(md5);
                    for (const match of body.toString('utf8').matchAll(/<Key>([^<]+)<\/Key>/gu)) {
                        objects.delete(match[1]!);
                    }
                    res.writeHead(200, { 'content-type': 'application/xml' });
                    res.end('<DeleteResult></DeleteResult>');
                    return;
                }

                if (req.method === 'POST' && parsedUrl.searchParams.has('uploads')) {
                    uploadCounter += 1;
                    const uploadId = `u-${uploadCounter}`;
                    const metadata: Record<string, string> = {};
                    for (const [hName, hValue] of Object.entries(req.headers)) {
                        if (hName.startsWith('x-amz-meta-') && typeof hValue === 'string') {
                            metadata[hName.slice('x-amz-meta-'.length)] = hValue;
                        }
                    }
                    uploads.set(uploadId, { key, metadata, parts: new Map() });
                    res.writeHead(200, { 'content-type': 'application/xml' });
                    res.end(`<InitiateMultipartUploadResult><UploadId>${uploadId}</UploadId></InitiateMultipartUploadResult>`);
                    return;
                }

                if (req.method === 'PUT' && parsedUrl.searchParams.has('uploadId')) {
                    const uploadId = parsedUrl.searchParams.get('uploadId')!;
                    const partNumber = Number(parsedUrl.searchParams.get('partNumber'));
                    const expectedMd5 = createHash('md5').update(body).digest();
                    if (req.headers['content-md5']) {
                        expect(req.headers['content-md5']).toBe(expectedMd5.toString('base64'));
                    }
                    uploads.get(uploadId)?.parts.set(partNumber, body);
                    res.writeHead(200, { etag: `"${expectedMd5.toString('hex')}"` });
                    res.end();
                    return;
                }

                if (req.method === 'POST' && parsedUrl.searchParams.has('uploadId')) {
                    const uploadId = parsedUrl.searchParams.get('uploadId')!;
                    const upload = uploads.get(uploadId)!;
                    const partNumbers = [...upload.parts.keys()].sort((a, b) => a - b);
                    const partMd5s = partNumbers.map((num) => createHash('md5').update(upload.parts.get(num)!).digest());
                    const compositeEtag = `${createHash('md5').update(Buffer.concat(partMd5s)).digest('hex')}-${partNumbers.length}`;
                    const assembled = Buffer.concat(partNumbers.map((num) => upload.parts.get(num)!));
                    objects.set(upload.key, { body: assembled, etag: compositeEtag, metadata: upload.metadata });
                    uploads.delete(uploadId);
                    res.writeHead(200, { 'content-type': 'application/xml' });
                    res.end(`<CompleteMultipartUploadResult><ETag>&quot;${compositeEtag}&quot;</ETag></CompleteMultipartUploadResult>`);
                    return;
                }

                if (req.method === 'DELETE' && parsedUrl.searchParams.has('uploadId')) {
                    uploads.delete(parsedUrl.searchParams.get('uploadId')!);
                    res.writeHead(204);
                    res.end();
                    return;
                }

                if (req.method === 'PUT') {
                    if (req.headers['if-none-match'] === '*' && objects.has(key)) {
                        res.writeHead(412, { 'content-type': 'application/xml' });
                        res.end('<Error><Code>PreconditionFailed</Code><Message>Already exists</Message></Error>');
                        return;
                    }
                    const md5 = createHash('md5').update(body).digest();
                    if (req.headers['content-md5']) {
                        expect(req.headers['content-md5']).toBe(md5.toString('base64'));
                    }
                    const metadata: Record<string, string> = {};
                    for (const [hName, hValue] of Object.entries(req.headers)) {
                        if (hName.startsWith('x-amz-meta-') && typeof hValue === 'string') {
                            metadata[hName.slice('x-amz-meta-'.length)] = hValue;
                        }
                    }
                    objects.set(key, { body, etag: md5.toString('hex'), metadata });
                    res.writeHead(200, { etag: `"${md5.toString('hex')}"` });
                    res.end();
                    return;
                }

                if (req.method === 'HEAD') {
                    const entry = objects.get(key);
                    if (!entry) {
                        res.writeHead(404);
                        res.end();
                        return;
                    }
                    const metaHeaders = Object.fromEntries(Object.entries(entry.metadata).map(([k, v]) => [`x-amz-meta-${k}`, v]));
                    res.writeHead(200, {
                        'content-length': String(entry.body.byteLength),
                        etag: `"${entry.etag}"`,
                        ...metaHeaders,
                    });
                    res.end();
                    return;
                }

                if (req.method === 'GET') {
                    const entry = objects.get(key);
                    if (!entry) {
                        res.writeHead(404, { 'content-type': 'application/xml' });
                        res.end('<Error><Code>NoSuchKey</Code><Message>Not found</Message></Error>');
                        return;
                    }
                    res.writeHead(200, {
                        'content-length': String(entry.body.byteLength),
                        etag: `"${entry.etag}"`,
                    });
                    res.end(entry.body);
                    return;
                }

                if (req.method === 'DELETE') {
                    objects.delete(key);
                    res.writeHead(204);
                    res.end();
                    return;
                }

                res.writeHead(400);
                res.end();
            });
        });
        servers.push(server);
        await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
        const { port } = server.address() as AddressInfo;
        const client = new S3Client({
            endpoint: `http://127.0.0.1:${port}`,
            region: 'ru-central1',
            credentials,
        });

        // Missing object throws 404 NotFound on HEAD and NoSuchKey on GET.
        await expect(client.send(new HeadObjectCommand({ Bucket: 'b', Key: 'missing' }))).rejects.toMatchObject({
            name: 'NotFound',
            $metadata: { httpStatusCode: 404 },
        });
        await expect(client.send(new GetObjectCommand({ Bucket: 'b', Key: 'missing' }))).rejects.toMatchObject({
            name: 'NoSuchKey',
            $metadata: { httpStatusCode: 404 },
        });

        // Put + Head + Get + conditional conflict.
        const payload = Buffer.from('hello mirror');
        const putResult = await client.send(
            new PutObjectCommand({
                Bucket: 'b',
                Key: 'evb-viewer/releases/v1.0.0/a.txt',
                Body: payload,
                ContentLength: payload.byteLength,
                ContentMD5: createHash('md5').update(payload).digest('base64'),
                Metadata: { sha256: createHash('sha256').update(payload).digest('hex') },
                IfNoneMatch: '*',
            }),
        );
        expect(putResult.ETag).toBe(`"${createHash('md5').update(payload).digest('hex')}"`);

        await expect(
            client.send(
                new PutObjectCommand({
                    Bucket: 'b',
                    Key: 'evb-viewer/releases/v1.0.0/a.txt',
                    Body: payload,
                    IfNoneMatch: '*',
                }),
            ),
        ).rejects.toMatchObject({ name: 'PreconditionFailed', $metadata: { httpStatusCode: 412 } });

        const headResult = await client.send(new HeadObjectCommand({ Bucket: 'b', Key: 'evb-viewer/releases/v1.0.0/a.txt' }));
        expect(headResult.ContentLength).toBe(payload.byteLength);
        expect(headResult.Metadata?.sha256).toBe(createHash('sha256').update(payload).digest('hex'));

        const getResult = await client.send(new GetObjectCommand({ Bucket: 'b', Key: 'evb-viewer/releases/v1.0.0/a.txt' }));
        expect(await getResult.Body?.transformToString()).toBe('hello mirror');

        // Multipart upload + ListObjectsV2 + DeleteObjects + DeleteObject + AbortMultipartUpload.
        const { UploadId } = await client.send(
            new CreateMultipartUploadCommand({
                Bucket: 'b',
                Key: 'evb-viewer/releases/v1.0.0/multi.bin',
                Metadata: { sha256: 'deadbeef' },
            }),
        );
        const part1 = Buffer.from('part-one-');
        const part2 = Buffer.from('part-two');
        const p1 = await client.send(
            new UploadPartCommand({
                Bucket: 'b',
                Key: 'evb-viewer/releases/v1.0.0/multi.bin',
                UploadId: UploadId!,
                PartNumber: 1,
                Body: part1,
                ContentLength: part1.byteLength,
                ContentMD5: createHash('md5').update(part1).digest('base64'),
            }),
        );
        const p2 = await client.send(
            new UploadPartCommand({
                Bucket: 'b',
                Key: 'evb-viewer/releases/v1.0.0/multi.bin',
                UploadId: UploadId!,
                PartNumber: 2,
                Body: part2,
                ContentLength: part2.byteLength,
                ContentMD5: createHash('md5').update(part2).digest('base64'),
            }),
        );
        const completed = await client.send(
            new CompleteMultipartUploadCommand({
                Bucket: 'b',
                Key: 'evb-viewer/releases/v1.0.0/multi.bin',
                UploadId: UploadId!,
                MultipartUpload: {
                    Parts: [
                        { PartNumber: 1, ETag: p1.ETag },
                        { PartNumber: 2, ETag: p2.ETag },
                    ],
                },
            }),
        );
        expect(completed.ETag).toMatch(/^"[a-f0-9]{32}-2"$/u);

        const listed = await client.send(new ListObjectsV2Command({ Bucket: 'b', Prefix: 'evb-viewer/releases/v1.0.0/' }));
        expect(listed.Contents?.map((entry: { Key?: string }) => entry.Key).sort()).toEqual([
            'evb-viewer/releases/v1.0.0/a.txt',
            'evb-viewer/releases/v1.0.0/multi.bin',
        ]);

        await client.send(
            new DeleteObjectsCommand({
                Bucket: 'b',
                Delete: { Objects: [{ Key: 'evb-viewer/releases/v1.0.0/multi.bin' }], Quiet: true },
            }),
        );
        expect(observedDeleteMd5).toHaveLength(1);
        expect(objects.has('evb-viewer/releases/v1.0.0/multi.bin')).toBe(false);

        await client.send(new DeleteObjectCommand({ Bucket: 'b', Key: 'evb-viewer/releases/v1.0.0/a.txt' }));
        expect(objects.size).toBe(0);

        const aborted = await client.send(new CreateMultipartUploadCommand({ Bucket: 'b', Key: 'evb-viewer/releases/v1.0.0/abort.bin' }));
        await client.send(
            new AbortMultipartUploadCommand({
                Bucket: 'b',
                Key: 'evb-viewer/releases/v1.0.0/abort.bin',
                UploadId: aborted.UploadId!,
            }),
        );
        expect(uploads.size).toBe(0);
    });

    it('aborts a stalled GetObject body stream after HTTP 200 headers via idle and total timeouts', async () => {
        const server = createServer((req, res) => {
            res.writeHead(200, { 'content-type': 'application/octet-stream' });
            res.write('partial-chunk');
            // Intentionally keep the socket open with no further data to simulate the
            // 364s ru-central1 stall where response headers arrived immediately.
            req.on('close', () => {
                res.end();
            });
        });
        servers.push(server);
        await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
        const { port } = server.address() as AddressInfo;

        const idleClient = new S3Client({
            endpoint: `http://127.0.0.1:${port}`,
            region: 'ru-central1',
            credentials,
            requestHandler: {
                socketTimeout: 50,
                requestTimeout: 5_000,
            },
        });
        const idleResponse = await idleClient.send(new GetObjectCommand({ Bucket: 'b', Key: 'stalled.bin' }));
        await expect(idleResponse.Body?.transformToByteArray()).rejects.toMatchObject({
            name: 'TimeoutError',
            message: expect.stringContaining('stalled for 50ms'),
        });

        const totalClient = new S3Client({
            endpoint: `http://127.0.0.1:${port}`,
            region: 'ru-central1',
            credentials,
            requestHandler: {
                socketTimeout: 5_000,
                requestTimeout: 150,
            },
        });
        const totalResponse = await totalClient.send(new GetObjectCommand({ Bucket: 'b', Key: 'slow.bin' }));
        await expect(totalResponse.Body?.transformToByteArray()).rejects.toMatchObject({
            name: 'TimeoutError',
            message: expect.stringContaining('timed out after 150ms'),
        });
    });

    it('treats HTTP 200 CompleteMultipartUpload inline <Error> XML as a retryable 500 error', async () => {
        const client = new S3Client({
            endpoint: 'https://mirror.example.test',
            region: 'ru-central1',
            credentials,
            fetchFn: async () =>
                new Response('<Error><Code>InternalError</Code><Message>Please try again</Message></Error>', {
                    status: 200,
                    headers: { 'content-type': 'application/xml' },
                }),
        });

        await expect(
            client.send(
                new CompleteMultipartUploadCommand({
                    Bucket: 'b',
                    Key: 'k',
                    UploadId: 'u1',
                    MultipartUpload: { Parts: [{ PartNumber: 1, ETag: '"a"' }] },
                }),
            ),
        ).rejects.toMatchObject({
            name: 'InternalError',
            $metadata: { httpStatusCode: 500 },
        });
    });
});
