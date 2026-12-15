import { mkdirSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { LOCALE_MESSAGES } from '@i18n-app';
import { DEFAULT_LOCALE, LOCALE_CODES } from '@i18n-core';

function escapeResource(value: string) {
    return value
        .replaceAll('\\', '\\\\')
        .replaceAll('"', '\\"')
        .replaceAll("'", "\\'")
        .replaceAll('&', '&amp;')
        .replaceAll('<', '&lt;')
        .replaceAll('>', '&gt;');
}

export function generateAndroidStrings(res: string) {
    for (const code of LOCALE_CODES) {
        const locale = LOCALE_MESSAGES[code];
        const directory = join(res, code === DEFAULT_LOCALE ? 'values' : `values-${code.replace('-', '-r')}`);
        const resources = { appName: locale.app.title, updateDownloading: locale.updates.downloadingTitle, ...locale.androidShell };
        const lines = Object.entries(resources).map(([key, value]) => {
            const name = key.replaceAll(/[A-Z]/gu, (letter) => `_${letter.toLowerCase()}`);
            return `    <string name="${name}" formatted="false">${escapeResource(value)}</string>`;
        });
        mkdirSync(directory, { recursive: true });
        writeFileSync(
            join(directory, 'strings.xml'),
            ['<?xml version="1.0" encoding="utf-8"?>', '<resources>', ...lines, '</resources>', ''].join('\n'),
        );
    }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    generateAndroidStrings(process.argv[2] ?? 'android/app/build/generated/res/androidShell');
}
