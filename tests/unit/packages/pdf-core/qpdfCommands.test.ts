import {describe, expect, it} from 'vitest';
import {getQpdfLosslessRewriteArgs, getQpdfOptimizeRewriteArgs} from '@pdf-core/qpdfCommands';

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
