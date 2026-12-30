import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

const SETTINGS_UPDATES_ACTION = ['settings', 'select-all', 'u', 'p', 'd', 'a', 't', 'e', 's', 'tab', 'enter'] as const;

describe('installed-update rehearsal driver (R14.2)', () => {
    it('keeps every rehearsal key mapped across Linux, macOS Swift, and Windows PowerShell drivers', () => {
        const readerSrc = readFileSync('scripts/release/rehearsal/installedReader.ts', 'utf8');
        const swiftSrc = readFileSync('scripts/release/rehearsal/installedWindow.swift', 'utf8');
        const psSrc = readFileSync('scripts/release/rehearsal/installedWindow.ps1', 'utf8');

        for (const key of [...new Set([...SETTINGS_UPDATES_ACTION, 'escape', 'close', 'down', 'up'])]) {
            expect(readerSrc, `installedReader.ts missing ${key}`).toMatch(new RegExp(`['"]?${key}['"]?\\s*:`, 'u'));
            expect(swiftSrc, `installedWindow.swift missing ${key}`).toContain(`"${key}":`);
            expect(psSrc, `installedWindow.ps1 missing ${key}`).toMatch(new RegExp(`['"]?${key}['"]?\\s*=`, 'u'));
        }
        // `select-all` must carry Cmd/Ctrl while plain filter letters and `tab` stay unmodified.
        expect(swiftSrc).toMatch(/\["settings",\s*"select-all"[^\]]*\]\.contains\(name\)\s*\?\s*\.maskCommand/u);
        expect(psSrc).toMatch(/@\('settings',\s*'select-all'/u);
    });
});
