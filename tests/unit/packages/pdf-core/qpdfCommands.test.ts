import {describe, expect, it} from 'vitest';
import {buildQpdfCommandArgs, getQpdfLosslessRewriteArgs, getQpdfOptimizeRewriteArgs, type TQpdfCommand} from '@pdf-core/qpdfCommands';

const INPUT = '/work/input.pdf';
const OUTPUT = '/work/output.pdf';

describe('getQpdfOptimizeRewriteArgs', () => {
    it('recompresses Flate streams at level 9 into object streams by default, without linearizing', () => {
        expect(getQpdfOptimizeRewriteArgs(INPUT, OUTPUT)).toEqual([
            '--stream-data=compress',
            '--recompress-flate',
            '--compression-level=9',
            '--object-streams=generate',
            INPUT,
            OUTPUT,
        ]);
    });

    it('linearizes on request', () => {
        expect(getQpdfOptimizeRewriteArgs(INPUT, OUTPUT, {compressStreams: true, linearize: true})).toEqual([
            '--stream-data=compress',
            '--recompress-flate',
            '--compression-level=9',
            '--object-streams=generate',
            '--linearize',
            INPUT,
            OUTPUT,
        ]);
    });

    it('preserves stream data when compression is off', () => {
        expect(getQpdfOptimizeRewriteArgs(INPUT, OUTPUT, {compressStreams: false})).toEqual([
            '--stream-data=preserve',
            '--object-streams=generate',
            INPUT,
            OUTPUT,
        ]);
        expect(getQpdfOptimizeRewriteArgs(INPUT, OUTPUT, {compressStreams: false, linearize: true})).toEqual([
            '--stream-data=preserve',
            '--object-streams=generate',
            '--linearize',
            INPUT,
            OUTPUT,
        ]);
    });

    it('leaves the Save As rewrite unchanged', () => {
        expect(getQpdfLosslessRewriteArgs(INPUT, OUTPUT)).toEqual([
            '--linearize',
            '--stream-data=preserve',
            '--object-streams=generate',
            INPUT,
            OUTPUT,
        ]);
    });
});

describe('buildQpdfCommandArgs', () => {
    const rewritePaths = {inputPath: INPUT, outputPath: OUTPUT};
    const input = '/in/0.pdf';
    const output = '/out/0.pdf';
    const paths = {input: () => input, output};
    const cases: Array<[string, TQpdfCommand, string[]]> = [
        ['check', {command: 'check', inputPath: INPUT}, ['--check', input]],
        ['page count', {command: 'page-count', inputPath: INPUT}, ['--show-npages', input]],
        ['rewrite', {command: 'rewrite', ...rewritePaths}, ['--stream-data=preserve', input, output]],
        [
            'repair',
            {command: 'conformance-repair', ...rewritePaths},
            ['--warning-exit-0', '--preserve-unreferenced', '--stream-data=preserve', input, output],
        ],
        [
            'lossless rewrite',
            {command: 'lossless-rewrite', ...rewritePaths},
            ['--linearize', '--stream-data=preserve', '--object-streams=generate', input, output],
        ],
        [
            'compressed optimize',
            {command: 'optimize-rewrite', ...rewritePaths, optimize: {compressStreams: true, linearize: false}},
            ['--stream-data=compress', '--recompress-flate', '--compression-level=9', '--object-streams=generate', input, output],
        ],
        [
            'linearized optimize with preserved streams',
            {command: 'optimize-rewrite', ...rewritePaths, optimize: {compressStreams: false, linearize: true}},
            ['--stream-data=preserve', '--object-streams=generate', '--linearize', input, output],
        ],
        ['discard', {command: 'discard', inputPath: INPUT}, ['--decode-level=none', '--compress-streams=n', input, '/dev/null']],
        ['version', {command: 'inspect', inspect: {kind: 'version'}}, ['--version']],
        ['pages', {command: 'inspect', inspect: {kind: 'pages', inputPath: INPUT}}, ['--show-pages', input]],
        ['JSON', {command: 'inspect', inspect: {kind: 'json', inputPath: INPUT}}, ['--json', input]],
        [
            'outlines',
            {command: 'inspect', inspect: {kind: 'json', inputPath: INPUT, key: 'outlines'}},
            ['--json', '--json-key=outlines', input],
        ],
        ['PDF objects', {command: 'inspect', inspect: {kind: 'json', inputPath: INPUT, key: 'qpdf'}}, ['--json', '--json-key=qpdf', input]],
        ['object', {command: 'inspect', inspect: {kind: 'object', inputPath: INPUT, objectNumber: '4'}}, ['--show-object=4', input]],
        [
            'raw stream',
            {command: 'inspect', inspect: {kind: 'object', inputPath: INPUT, objectNumber: '004', generation: '02', stream: 'raw'}},
            ['--show-object=004,02', '--raw-stream-data', input],
        ],
        [
            'filtered stream',
            {command: 'inspect', inspect: {kind: 'object', inputPath: INPUT, objectNumber: '4', stream: 'filtered'}},
            ['--show-object=4', '--filtered-stream-data', input],
        ],
        ['page subset', {command: 'page-subset', ...rewritePaths, range: '3,1'}, [input, '--pages', input, '3,1', '--', output]],
        [
            'assemble from empty',
            {command: 'assemble-pages', pages: [{source: 'file', inputPath: INPUT}], outputPath: OUTPUT},
            ['--empty', '--pages', input, '--', output],
        ],
        [
            'rotate in supplied order',
            {
                command: 'rotate',
                ...rewritePaths,
                rotations: [
                    {degrees: 270, range: '1-z:odd'},
                    {degrees: 0, range: '2'},
                ],
            },
            ['--rotate=270:1-z:odd', '--rotate=0:2', input, output],
        ],
        ['QDF', {command: 'qdf', ...rewritePaths}, ['--qdf', '--object-streams=disable', input, output]],
        ['default rewrite', {command: 'default-rewrite', ...rewritePaths}, [input, output]],
        ['warning exit zero', {command: 'default-rewrite', ...rewritePaths, warningExitZero: true}, ['--warning-exit-0', input, output]],
    ];
    it.each(cases)('emits incumbent argv for %s', (_name, command, expected) => {
        expect(buildQpdfCommandArgs(command, paths)).toEqual(expected);
    });

    it.each([
        [2, ['--allow-weak-crypto'], '40', []],
        [3, ['--allow-weak-crypto'], '128', ['--use-aes=n']],
        [4, [], '128', ['--use-aes=y']],
        [5, ['--allow-weak-crypto'], '256', ['--force-R5']],
        [6, [], '256', []],
    ] as const)('preserves fixture encryption flags for revision %i', (revision, weak, bits, flags) => {
        expect(
            buildQpdfCommandArgs(
                {
                    command: 'fixture-encrypt',
                    ...rewritePaths,
                    revision,
                    userPassword: '',
                    ownerPassword: 'owner',
                    preserveStreamData: true,
                    disableObjectStreams: true,
                },
                paths,
            ),
        ).toEqual([
            '--stream-data=preserve',
            '--object-streams=disable',
            ...weak,
            '--encrypt',
            '',
            'owner',
            bits,
            ...flags,
            '--',
            input,
            output,
        ]);
    });

    it.each([
        {command: 'page-subset', ...rewritePaths, range: '--check'},
        {command: 'inspect', inspect: {kind: 'object', inputPath: INPUT, objectNumber: '4,0'}},
        {command: 'inspect', inspect: {kind: 'object', inputPath: INPUT, objectNumber: '4', generation: '--raw-stream-data'}},
        {command: 'assemble-pages', outputPath: OUTPUT, pages: []},
        {command: 'assemble-pages', outputPath: OUTPUT, pages: [{source: 'primary', range: '1'}]},
    ] satisfies TQpdfCommand[])('rejects malformed $command operands', (command) => {
        expect(() => buildQpdfCommandArgs(command, paths)).toThrow(RangeError);
    });
});
