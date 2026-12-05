import {resolve} from 'node:path';
import {describe, expect, it, vi} from 'vitest';
import {
    buildDesktopQpdfInvocation,
    executeDesktopQpdfCommand,
    getDesktopQpdfOutputPath,
    loadQpdfModuleFactory,
    loadQpdfWasmModule,
    type TQpdfEmscriptenFactory,
} from '@node-runtime/qpdfWasmRunner';

describe('buildDesktopQpdfInvocation', () => {
    it.each([
        ['drive letters', 'C:\\Users\\test\\in.pdf', 'D:\\out\\result.pdf'],
        ['UNC paths', '\\\\server\\share\\folder\\in.pdf', '\\\\server\\share\\result.pdf'],
        ['Unicode and spaces', 'C:\\資料\\файл with spaces.pdf', 'D:\\出力\\résultat.pdf'],
        ['CR', 'C:\\folder\\in\r.pdf', 'D:\\out\\result\r.pdf'],
        ['LF', 'C:\\folder\\in\n.pdf', 'D:\\out\\result\n.pdf'],
        ['CRLF', 'C:\\folder\\in\r\n.pdf', 'D:\\out\\result\r\n.pdf'],
        ['flag and null-device lookalikes', '--check', 'NUL'],
    ])('preserves %s in host slots and repeats just one guest mount', (_name, inputPath, outputPath) => {
        const command = {command: 'page-subset' as const, inputPath, range: '3,1', outputPath};
        expect(buildDesktopQpdfInvocation(command)).toEqual({
            inputs: [{hostPath: inputPath, virtualName: '0.pdf', virtualPath: '/in/0.pdf'}],
            outputHostPath: outputPath,
            virtualArgs: ['/in/0.pdf', '--pages', '/in/0.pdf', '3,1', '--', '/out/0.pdf'],
        });
    });

    it('resolves relative paths against cwd and assigns mounts in first-use order', () => {
        const cwd = resolve('qpdf-work');
        const command = {
            command: 'assemble-pages',
            primaryInputPath: 'primary.pdf',
            coalesceContents: true,
            pages: [
                {source: 'file', inputPath: '1-3', range: '2-z'},
                {source: 'primary', range: '1'},
                {source: 'file', inputPath: resolve(cwd, '1-3'), range: '1'},
                {source: 'file', inputPath: '--other.pdf'},
            ],
            outputPath: 'sub/result.pdf',
        } as const;
        const invocation = buildDesktopQpdfInvocation(command, cwd);
        expect(invocation.inputs.map(({hostPath}) => hostPath)).toEqual([
            resolve(cwd, 'primary.pdf'),
            resolve(cwd, '1-3'),
            resolve(cwd, '--other.pdf'),
        ]);
        expect(invocation.virtualArgs).toEqual([
            '/in/0.pdf',
            '--coalesce-contents',
            '--pages',
            '/in/1.pdf',
            '2-z',
            '.',
            '1',
            '/in/1.pdf',
            '1',
            '/in/2.pdf',
            '--',
            '/out/0.pdf',
        ]);
        expect(invocation.outputHostPath).toBe(resolve(cwd, 'sub/result.pdf'));
        expect(getDesktopQpdfOutputPath(command, cwd)).toBe(invocation.outputHostPath);
    });

    it.runIf(process.platform === 'win32')('preserves mixed drive and UNC absolute paths with a Windows cwd', () => {
        const inputPath = 'C:\\資料\\файл.pdf';
        const outputPath = '\\\\server\\share\\result.pdf';
        const invocation = buildDesktopQpdfInvocation({command: 'rewrite', inputPath, outputPath}, 'D:\\work');
        expect(invocation.inputs[0]?.hostPath).toBe(inputPath);
        expect(invocation.outputHostPath).toBe(outputPath);
    });

    it('does not interpret a CRLF-containing range as argv', () => {
        expect(() =>
            buildDesktopQpdfInvocation({
                command: 'page-subset',
                inputPath: 'in.pdf',
                outputPath: 'out.pdf',
                range: '1\r\n--check',
            }),
        ).toThrow(expect.objectContaining({code: 'invalid-request'}));
    });

    it('uses the guest null device only for discard', () => {
        const command = {command: 'discard' as const, inputPath: 'NUL'};
        expect(buildDesktopQpdfInvocation(command)).toEqual({
            inputs: [{hostPath: 'NUL', virtualName: '0.pdf', virtualPath: '/in/0.pdf'}],
            outputHostPath: null,
            virtualArgs: ['--decode-level=none', '--compress-streams=n', '/in/0.pdf', '/dev/null'],
        });
    });
});

describe('Desktop qpdf startup bridge', () => {
    it.each(['instantiate rejection', 'receiver throw'])(
        'fails promptly on a %s and starts a fresh instance on the next command',
        async (mode) => {
            const wasmPath = resolve('public/wasm/evb-qpdf.wasm');
            const [module, realFactory] = await Promise.all([
                loadQpdfWasmModule(wasmPath),
                loadQpdfModuleFactory(resolve('public/wasm/evb-qpdf.mjs')),
            ]);
            const command = {command: 'inspect', inspect: {kind: 'version'}} as const;
            const fault = new Error(`Injected ${mode}`);
            const seen: WebAssembly.Instance[] = [];
            const factory = vi.fn<TQpdfEmscriptenFactory>((options) =>
                realFactory({
                    ...options,
                    instantiateWasm(imports, receive) {
                        return options.instantiateWasm(imports, (instance, compiled) => {
                            seen.push(instance);
                            receive(instance, compiled);
                        });
                    },
                }),
            );
            const instantiate = vi.spyOn(WebAssembly, 'instantiate');
            if (mode === 'instantiate rejection') {
                instantiate.mockRejectedValueOnce(fault);
            } else {
                factory.mockImplementationOnce((options) =>
                    realFactory({
                        ...options,
                        instantiateWasm(imports) {
                            return options.instantiateWasm(imports, (instance) => {
                                seen.push(instance);
                                throw fault;
                            });
                        },
                    }),
                );
            }

            try {
                // The real factory stays pending if its receiver never completes.
                await expect(executeDesktopQpdfCommand(module, factory, command)).rejects.toMatchObject({
                    code: 'native-failure',
                    message: expect.stringContaining(fault.message),
                });
                const result = await executeDesktopQpdfCommand(module, factory, command);
                expect(result).toMatchObject({exitCode: 0, stdout: expect.stringContaining('qpdf version')});
                expect(factory).toHaveBeenCalledTimes(2);
                expect(instantiate).toHaveBeenCalledTimes(2);
                expect(seen).toHaveLength(mode === 'receiver throw' ? 2 : 1);
                expect(new Set(seen).size).toBe(seen.length);
            } finally {
                instantiate.mockRestore();
            }
        },
    );
});
