import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';

interface IDynamicCodeAnalysis {
    allowedIdioms: string[];
    violations: Array<{
        excerpt: string;
        kind: string;
    }>;
}

interface IWorkerDynamicCodePolicyModule {
    analyzeDynamicCodeConstruction: (content: string) => IDynamicCodeAnalysis;
}

const { analyzeDynamicCodeConstruction } = (await import(
    pathToFileURL(path.resolve(process.cwd(), 'scripts/lib/worker-dynamic-code-policy.mjs')).href
)) as IWorkerDynamicCodePolicyModule;

function violationKinds(content: string) {
    return analyzeDynamicCodeConstruction(content).violations.map(({ kind }) => kind);
}

// The analyzer is a textual scan for bare `eval`/`Function` construction call
// sites in a worker bundle. These tests describe exactly that: they do not
// claim aliased references or computed member access are caught.
describe('worker dynamic code policy', () => {
    it.each([
        ['const value=eval("1+1");', 'eval('],
        ['const fn=new Function("return 1");', 'new Function('],
    ])('flags %s', (content, expectedKind) => {
        expect(violationKinds(content)).toEqual([expectedKind]);
    });

    it('does not let a near-miss of an allowed idiom pass', () => {
        expect(violationKinds('Function("return this; " + payload)()')).toEqual(['Function(']);
        expect(violationKinds("Function('return require(\"'+a+'\").run('+b+')')()")).toEqual(['Function(']);
    });
});
