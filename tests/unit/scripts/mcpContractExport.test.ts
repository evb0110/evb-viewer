import { execFileSync } from 'node:child_process';
import { resolve } from 'node:path';
import { expect, it } from 'vitest';

const root = resolve(import.meta.dirname, '..', '..', '..');

// The native server embeds the exported file, so an edit to packages/contracts/mcp
// without a new export would leave the two servers answering differently.
it('keeps the MCP contract of the native server equal to packages/contracts/mcp', () => {
    const output = execFileSync(process.execPath, ['desktop/scripts/export-mcp-contract.mjs', '--check'], { cwd: root, encoding: 'utf8' });
    expect(output).toContain('up to date');
}, 60_000);
