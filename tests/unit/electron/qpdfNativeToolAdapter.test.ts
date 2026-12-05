import {beforeEach, describe, expect, it, vi} from 'vitest';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import type {TQpdfCommand} from '@pdf-core/qpdfCommands';

const {runDesktopQpdfWasm} = vi.hoisted(() => ({runDesktopQpdfWasm: vi.fn()}));
vi.mock('@electron/native-tools/qpdfWasmWorkerClient', () => ({runDesktopQpdfWasm}));

const wasmPath = '/tools/evb-qpdf.wasm';
const result = {exitCode: 0, stdout: '', stderr: ''};
const cases: Array<[string, string[], TQpdfCommand]> = [
    ['check', ['--check', 'in.pdf'], {command: 'check', inputPath: 'in.pdf'}],
    [
        'inspect an object',
        ['--show-object=012,03', 'in.pdf'],
        {command: 'inspect', inspect: {kind: 'object', inputPath: 'in.pdf', objectNumber: '012', generation: '03'}},
    ],
    [
        'extract annotation geometry',
        ['--empty', '--pages', 'in.pdf', '2-z', '--', 'out.pdf'],
        {command: 'assemble-pages', pages: [{source: 'file', inputPath: 'in.pdf', range: '2-z'}], outputPath: 'out.pdf'},
    ],
    [
        'assemble the batch in supplied order',
        ['--empty', '--pages', 'b.pdf', 'a.pdf', 'b.pdf', '--', 'out.pdf'],
        {
            command: 'assemble-pages',
            pages: [
                {source: 'file', inputPath: 'b.pdf'},
                {source: 'file', inputPath: 'a.pdf'},
                {source: 'file', inputPath: 'b.pdf'},
            ],
            outputPath: 'out.pdf',
        },
    ],
    [
        'coalesce with the primary catalog',
        ['a.pdf', '--coalesce-contents', '--pages', 'b.pdf', '2', '.', '1', 'b.pdf', '1', '--', 'out.pdf'],
        {
            command: 'assemble-pages',
            primaryInputPath: 'a.pdf',
            coalesceContents: true,
            pages: [
                {source: 'file', inputPath: 'b.pdf', range: '2'},
                {source: 'primary', range: '1'},
                {source: 'file', inputPath: 'b.pdf', range: '1'},
            ],
            outputPath: 'out.pdf',
        },
    ],
    [
        'rotate in supplied order',
        ['in.pdf', '--rotate=270:1-z:odd', '--rotate=0:2', 'out.pdf'],
        {
            command: 'rotate',
            inputPath: 'in.pdf',
            outputPath: 'out.pdf',
            rotations: [
                {degrees: 270, range: '1-z:odd'},
                {degrees: 0, range: '2'},
            ],
        },
    ],
];

describe('native-tool qpdf compatibility port', () => {
    beforeEach(() => {
        runDesktopQpdfWasm.mockReset().mockResolvedValue(result);
    });

    it.each(cases)('translates the incumbent argv to %s', async (_name, args, expected) => {
        const onClose = vi.fn();
        const options = {
            signal: new AbortController().signal,
            cwd: '/tmp/work',
            timeoutMs: 42,
            allowedExitCodes: [0, 3],
            commandLabel: 'qpdf-port-test',
            cancelGroup: 'qpdf-test',
            maxStdoutBytes: 100,
            maxStderrBytes: 200,
            rejectOnStdoutTruncation: true,
            onTerminationProof: vi.fn(),
        };

        await expect(runNativeToolCommand(wasmPath, args, {...options, onClose})).resolves.toEqual(result);
        expect(runDesktopQpdfWasm).toHaveBeenCalledExactlyOnceWith(expected, {...options, wasmPath});
        expect(onClose).toHaveBeenCalledOnce();
    });

    it.each([
        ['--show-object=4,g', 'in.pdf'],
        ['in.pdf', '--rotate=90:--check', 'out.pdf'],
        ['in.pdf', '--coalesce-contents', '--pages', '.', '--check', '--', 'out.pdf'],
    ])('refuses malformed legacy argv and calls onClose', async (...args) => {
        const onClose = vi.fn();
        await expect(runNativeToolCommand(wasmPath, args, {onClose})).rejects.toMatchObject({code: 'invalid-request'});
        expect(runDesktopQpdfWasm).not.toHaveBeenCalled();
        expect(onClose).toHaveBeenCalledOnce();
    });

    it('calls onClose when the qpdf worker rejects the named request', async () => {
        const fault = new Error('worker failed');
        const onClose = vi.fn();
        runDesktopQpdfWasm.mockRejectedValueOnce(fault);
        await expect(runNativeToolCommand(wasmPath, ['--check', 'in.pdf'], {onClose})).rejects.toBe(fault);
        expect(onClose).toHaveBeenCalledOnce();
    });
});
