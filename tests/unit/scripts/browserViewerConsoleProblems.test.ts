import { EventEmitter } from 'node:events';
import type { Page } from 'playwright';
import { describe, expect, it } from 'vitest';
import { collectConsoleProblems } from '@tests/integration/browser/browserViewer';

const ORIGIN = 'http://127.0.0.1:44333';
const WORKER_URL = `${ORIGIN}/_nuxt/nativeWasmThread.worker-Bu9ZCSAF.js`;

interface IFakeResponseOptions {
    url?: string;
    status?: number;
    resourceType?: string;
    headers?: Record<string, string>;
}

interface IFakeRequestOptions {
    url?: string;
    resourceType?: string;
    errorText?: string;
}

function createFakePage(pageUrl = `${ORIGIN}/`) {
    const emitter = new EventEmitter();
    const page = {
        on: (event: string, listener: (...args: unknown[]) => void) => {
            emitter.on(event, listener);
            return page;
        },
        url: () => pageUrl,
    } as unknown as Page;

    const emitResponse = ({
        url = WORKER_URL,
        status = 200,
        resourceType = 'script',
        headers = {
            'content-type': 'text/javascript; charset=utf-8',
            'cross-origin-embedder-policy': 'require-corp',
            'cross-origin-resource-policy': 'same-origin',
        },
    }: IFakeResponseOptions = {}) => {
        emitter.emit('response', {
            url: () => url,
            status: () => status,
            headers: () => headers,
            request: () => ({ resourceType: () => resourceType }),
        });
    };

    const emitRequestFailed = ({
        url = WORKER_URL,
        resourceType = 'script',
        errorText = 'net::ERR_BLOCKED_BY_RESPONSE',
    }: IFakeRequestOptions = {}) => {
        emitter.emit('requestfailed', {
            url: () => url,
            resourceType: () => resourceType,
            failure: () => ({ errorText }),
        });
    };

    const emitConsole = (type: string, text: string) => {
        emitter.emit('console', {
            type: () => type,
            text: () => text,
        });
    };

    return { page, emitResponse, emitRequestFailed, emitConsole };
}

describe('collectConsoleProblems', () => {
    it('ignores Chromium 153 mislabelled nested-worker ERR_BLOCKED_BY_RESPONSE only after verifying COEP, CORP, and JS content type on the same page', () => {
        // 200 OK with COEP require-corp, CORP same-origin, and JS content-type.
        const page200 = createFakePage();
        const problems200 = collectConsoleProblems(page200.page);
        page200.emitResponse({ status: 200 });
        page200.emitRequestFailed({ errorText: 'net::ERR_BLOCKED_BY_RESPONSE' });
        expect(problems200).toEqual([]);

        // 304 Not Modified revalidation with COEP require-corp and CORP cross-origin (Content-Type omitted per RFC 9110).
        const page304 = createFakePage();
        const problems304 = collectConsoleProblems(page304.page);
        page304.emitResponse({
            status: 304,
            headers: {
                'cross-origin-embedder-policy': 'require-corp',
                'cross-origin-resource-policy': 'cross-origin',
            },
        });
        page304.emitRequestFailed({ errorText: 'net::ERR_BLOCKED_BY_RESPONSE' });
        expect(problems304).toEqual([]);

        // Existing net::ERR_ABORTED teardown allowance stays unchanged.
        const pageAborted = createFakePage();
        const problemsAborted = collectConsoleProblems(pageAborted.page);
        pageAborted.emitRequestFailed({ errorText: 'net::ERR_ABORTED' });
        expect(problemsAborted).toEqual([]);
    });

    it('still fails on real missing-COEP, missing-CORP, non-JS, cross-origin, non-script, unverified, or console-error responses', () => {
        // 1. Unverified script (real COEP block on first load where no 200/304 COEP response ever succeeded).
        const unverified = createFakePage();
        const unverifiedProblems = collectConsoleProblems(unverified.page);
        unverified.emitRequestFailed({ errorText: 'net::ERR_BLOCKED_BY_RESPONSE' });
        expect(unverifiedProblems).toEqual([`requestfailed: net::ERR_BLOCKED_BY_RESPONSE script ${WORKER_URL}`]);

        // 2. Missing COEP header on earlier response.
        const missingCoep = createFakePage();
        const missingCoepProblems = collectConsoleProblems(missingCoep.page);
        missingCoep.emitResponse({
            headers: {
                'content-type': 'text/javascript; charset=utf-8',
                'cross-origin-resource-policy': 'same-origin',
            },
        });
        missingCoep.emitRequestFailed({ errorText: 'net::ERR_BLOCKED_BY_RESPONSE' });
        expect(missingCoepProblems).toEqual([`requestfailed: net::ERR_BLOCKED_BY_RESPONSE script ${WORKER_URL}`]);

        // 3. Missing CORP header on earlier response.
        const missingCorp = createFakePage();
        const missingCorpProblems = collectConsoleProblems(missingCorp.page);
        missingCorp.emitResponse({
            headers: {
                'content-type': 'text/javascript; charset=utf-8',
                'cross-origin-embedder-policy': 'require-corp',
            },
        });
        missingCorp.emitRequestFailed({ errorText: 'net::ERR_BLOCKED_BY_RESPONSE' });
        expect(missingCorpProblems).toEqual([`requestfailed: net::ERR_BLOCKED_BY_RESPONSE script ${WORKER_URL}`]);

        // 4. Wrong MIME type (e.g. text/html error page with nosniff).
        const wrongMime = createFakePage();
        const wrongMimeProblems = collectConsoleProblems(wrongMime.page);
        wrongMime.emitResponse({
            headers: {
                'content-type': 'text/html; charset=utf-8',
                'cross-origin-embedder-policy': 'require-corp',
                'cross-origin-resource-policy': 'same-origin',
            },
        });
        wrongMime.emitRequestFailed({ errorText: 'net::ERR_BLOCKED_BY_RESPONSE' });
        expect(wrongMimeProblems).toEqual([`requestfailed: net::ERR_BLOCKED_BY_RESPONSE script ${WORKER_URL}`]);

        // 5. Cross-origin script URL.
        const crossOrigin = createFakePage();
        const crossOriginUrl = 'http://127.0.0.1:55555/_nuxt/nativeWasmThread.worker.js';
        const crossOriginProblems = collectConsoleProblems(crossOrigin.page);
        crossOrigin.emitResponse({ url: crossOriginUrl });
        crossOrigin.emitRequestFailed({ url: crossOriginUrl, errorText: 'net::ERR_BLOCKED_BY_RESPONSE' });
        expect(crossOriginProblems).toEqual([`requestfailed: net::ERR_BLOCKED_BY_RESPONSE script ${crossOriginUrl}`]);

        // 6. Non-script resource type.
        const nonScript = createFakePage();
        const nonScriptProblems = collectConsoleProblems(nonScript.page);
        nonScript.emitResponse({ resourceType: 'fetch' });
        nonScript.emitRequestFailed({ resourceType: 'fetch', errorText: 'net::ERR_BLOCKED_BY_RESPONSE' });
        expect(nonScriptProblems).toEqual([`requestfailed: net::ERR_BLOCKED_BY_RESPONSE fetch ${WORKER_URL}`]);

        // 7. Console error alongside a verified script failure is still recorded.
        const withConsoleError = createFakePage();
        const withConsoleErrorProblems = collectConsoleProblems(withConsoleError.page);
        withConsoleError.emitResponse({ status: 200 });
        withConsoleError.emitRequestFailed({ errorText: 'net::ERR_BLOCKED_BY_RESPONSE' });
        withConsoleError.emitConsole('error', 'Worker initialization failed');
        expect(withConsoleErrorProblems).toEqual(['error: Worker initialization failed']);
    });
});
