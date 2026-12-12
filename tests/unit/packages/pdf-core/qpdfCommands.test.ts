import { describe, expect, it } from 'vitest';
import { buildQpdfCommandArgs, getQpdfOptimizeRewriteArgs, type TQpdfCommand } from '@pdf-core/qpdfCommands';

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

    it('preserves stream data when compression is off', () => {
        expect(getQpdfOptimizeRewriteArgs(INPUT, OUTPUT, { compressStreams: false })).toEqual([
            '--stream-data=preserve',
            '--object-streams=generate',
            INPUT,
            OUTPUT,
        ]);
        expect(getQpdfOptimizeRewriteArgs(INPUT, OUTPUT, { compressStreams: false, linearize: true })).toEqual([
            '--stream-data=preserve',
            '--object-streams=generate',
            '--linearize',
            INPUT,
            OUTPUT,
        ]);
    });
});

describe('buildQpdfCommandArgs', () => {
    const rewritePaths = { inputPath: INPUT, outputPath: OUTPUT };
    const input = '/in/0.pdf';
    const output = '/out/0.pdf';
    const paths = { input: () => input, output };
    const cases: Array<[string, TQpdfCommand, string[]]> = [
        ['check', { command: 'check', inputPath: INPUT }, ['--check', input]],
        ['rewrite', { command: 'rewrite', ...rewritePaths }, ['--stream-data=preserve', input, output]],
        [
            'raw stream',
            { command: 'inspect', inspect: { kind: 'object', inputPath: INPUT, objectNumber: '004', generation: '02', stream: 'raw' } },
            ['--show-object=004,02', '--raw-stream-data', input],
        ],
        ['page subset', { command: 'page-subset', ...rewritePaths, range: '3,1' }, [input, '--pages', input, '3,1', '--', output]],
        [
            'rotate in supplied order',
            {
                command: 'rotate',
                ...rewritePaths,
                rotations: [
                    { degrees: 270, range: '1-z:odd' },
                    { degrees: 0, range: '2' },
                ],
            },
            ['--rotate=270:1-z:odd', '--rotate=0:2', input, output],
        ],
    ];
    it.each(cases)('emits incumbent argv for %s', (_name, command, expected) => {
        expect(buildQpdfCommandArgs(command, paths)).toEqual(expected);
    });

    it.each([
        { command: 'page-subset', ...rewritePaths, range: '--check' },
        { command: 'inspect', inspect: { kind: 'object', inputPath: INPUT, objectNumber: '4,0' } },
        { command: 'inspect', inspect: { kind: 'object', inputPath: INPUT, objectNumber: '4', generation: '--raw-stream-data' } },
        { command: 'assemble-pages', outputPath: OUTPUT, pages: [] },
        { command: 'assemble-pages', outputPath: OUTPUT, pages: [{ source: 'primary', range: '1' }] },
    ] satisfies TQpdfCommand[])('rejects malformed $command operands', (command) => {
        expect(() => buildQpdfCommandArgs(command, paths)).toThrow(RangeError);
    });
});
