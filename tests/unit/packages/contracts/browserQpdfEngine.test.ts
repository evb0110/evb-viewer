import {describe, expect, it} from 'vitest';
import {BROWSER_QPDF_COMMANDS, BROWSER_QPDF_OPTIMIZE_COMMAND, parseBrowserQpdfEngineRequest} from '@contracts/browserQpdfEngine';

const input = new Uint8Array([0x25, 0x50, 0x44, 0x46]);

function runRequest(payload: Record<string, unknown>) {
    return {
        id: 7,
        type: 'run',
        payload: {
            input,
            ...payload,
        },
    };
}

describe('browser qpdf engine request allowlist', () => {
    it('admits the optimize rewrite by name, with its two flags', () => {
        expect(BROWSER_QPDF_COMMANDS).toContain(BROWSER_QPDF_OPTIMIZE_COMMAND);
        for (const optimize of [
            {compressStreams: true, linearize: false},
            {compressStreams: false, linearize: true},
        ]) {
            expect(parseBrowserQpdfEngineRequest(runRequest({command: 'optimize-rewrite', optimize}))).toEqual({
                id: 7,
                type: 'run',
                payload: {
                    command: 'optimize-rewrite',
                    input,
                    optimize,
                },
            });
        }
    });

    it('refuses an optimize rewrite without its flags or with anything else in them', () => {
        for (const optimize of [
            undefined,
            {compressStreams: true},
            {compressStreams: 'yes', linearize: false},
            {compressStreams: true, linearize: false, args: ['--decrypt']},
            ['--stream-data=compress'],
        ]) {
            expect(parseBrowserQpdfEngineRequest(runRequest({command: 'optimize-rewrite', optimize}))).toBeNull();
        }
    });

    it('never takes a command line: raw qpdf flags are not commands', () => {
        for (const command of ['--stream-data=compress', '--recompress-flate', '--compression-level=9', 'optimize', '']) {
            expect(parseBrowserQpdfEngineRequest(runRequest({command}))).toBeNull();
        }
    });

    it('keeps the fixed commands as they were, dropping optimize flags they do not read', () => {
        for (const command of ['check', 'page-count', 'rewrite', 'lossless-rewrite', 'conformance-repair']) {
            expect(parseBrowserQpdfEngineRequest(runRequest({command, optimize: {compressStreams: true, linearize: true}}))).toEqual({
                id: 7,
                type: 'run',
                payload: {
                    command,
                    input,
                },
            });
        }
    });
});
