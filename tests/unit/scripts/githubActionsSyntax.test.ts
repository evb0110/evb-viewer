import { readFile } from 'node:fs/promises';
import { describe, expect, it } from 'vitest';
import { checkGithubActionsSyntax } from '@scripts/checkGithubActionsSyntax';

const USES_PATTERN = /^\s*(?:-\s*)?uses:\s*['"]?([^\s'"#]+)['"]?/gmu;
const PINNED_ACTION_REF_PATTERN = /^([\w.-]+\/[\w./-]+)@([0-9a-f]{40})$/u;

describe('GitHub Actions YAML syntax', () => {
    it('pins every external action to one 40-hex commit SHA across workflows and composite actions', async () => {
        const files = await checkGithubActionsSyntax();
        const pinsByAction = new Map<string, Map<string, string[]>>();
        const unpinned: string[] = [];
        for (const file of files) {
            const content = await readFile(file, 'utf8');
            for (const match of content.matchAll(USES_PATTERN)) {
                const ref = match[1];
                if (ref === undefined || ref.startsWith('./') || ref.startsWith('docker://')) {
                    continue;
                }
                const pinned = PINNED_ACTION_REF_PATTERN.exec(ref);
                if (!pinned) {
                    unpinned.push(`${file}: ${ref}`);
                    continue;
                }
                const [, action, sha] = pinned;
                if (action === undefined || sha === undefined) {
                    continue;
                }
                const shas = pinsByAction.get(action) ?? new Map<string, string[]>();
                shas.set(sha, [...(shas.get(sha) ?? []), file]);
                pinsByAction.set(action, shas);
            }
        }

        expect(unpinned).toEqual([]);
        expect(pinsByAction.get('actions/checkout')?.size).toBe(1);
        const divergent = [...pinsByAction]
            .filter(([, shas]) => shas.size > 1)
            .map(([action, shas]) => `${action}: ${[...shas].map(([sha, where]) => `${sha} (${where.join(', ')})`).join(' vs ')}`);
        expect(divergent).toEqual([]);
    });
});
