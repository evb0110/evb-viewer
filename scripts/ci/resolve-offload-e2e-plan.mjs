#!/usr/bin/env node

import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { listEsbuildOnlyBrowserSpecs, listNuxtAppBrowserSpecs } from '../lib/browser-integration-shards.mjs';

/**
 * Resolves the exact setup and execution plan for `.github/workflows/offload.yml`'s
 * `e2e_targeted` job using the repository's own shard and spec planners so
 * `offload.yml` stays in sync with `ci.yml`.
 *
 * @param {{
 *   suite: string,
 *   filter?: string,
 * }} input
 */
export function resolveOffloadE2EPlan({ suite, filter = '' }) {
    const trimmedFilter = filter.trim();

    if (suite === 'scan-cleanup-native') {
        if (trimmedFilter) {
            throw new Error(`suite=scan-cleanup-native does not accept filter=${trimmedFilter}`);
        }
        return {
            needs_node: 'false',
            needs_strict_build: 'false',
            needs_chromium: 'false',
            needs_electron: 'false',
            needs_tessdata: 'false',
            apt_group: '',
            extra_apt_packages: '',
            browser_mode: '',
            electron_project: '',
            electron_spec: '',
        };
    }

    if (suite === 'scan-cleanup-export') {
        if (trimmedFilter) {
            throw new Error(`suite=scan-cleanup-export does not accept filter=${trimmedFilter}`);
        }
        return {
            needs_node: 'true',
            needs_strict_build: 'true',
            needs_chromium: 'false',
            needs_electron: 'false',
            needs_tessdata: 'false',
            apt_group: 'pdf',
            extra_apt_packages: '',
            browser_mode: '',
            electron_project: '',
            electron_spec: '',
        };
    }

    if (suite === 'browser-integration') {
        if (!trimmedFilter) {
            throw new Error('suite=browser-integration requires a registered spec path in filter.');
        }
        const esbuildSpecs = new Set(listEsbuildOnlyBrowserSpecs());
        const nuxtSpecs = new Set(listNuxtAppBrowserSpecs());
        if (esbuildSpecs.has(trimmedFilter)) {
            return {
                needs_node: 'true',
                needs_strict_build: 'false',
                needs_chromium: 'true',
                needs_electron: 'false',
                needs_tessdata: 'false',
                apt_group: 'chromium-pdf',
                extra_apt_packages: '',
                browser_mode: 'esbuild',
                electron_project: '',
                electron_spec: '',
            };
        }
        if (nuxtSpecs.has(trimmedFilter)) {
            return {
                needs_node: 'true',
                needs_strict_build: 'true',
                needs_chromium: 'true',
                needs_electron: 'false',
                needs_tessdata: 'true',
                apt_group: 'chromium-djvu-print',
                extra_apt_packages: '',
                browser_mode: 'nuxt',
                electron_project: '',
                electron_spec: '',
            };
        }
        throw new Error(`Unknown browser-integration spec: ${trimmedFilter}`);
    }

    throw new Error(`Unknown e2e-targeted suite: ${suite} (expected browser-integration, scan-cleanup-export, or scan-cleanup-native)`);
}

const isDirectRun = process.argv[1] !== undefined && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isDirectRun) {
    const plan = resolveOffloadE2EPlan({
        suite: process.env.INPUT_SUITE ?? '',
        filter: process.env.INPUT_FILTER ?? '',
    });
    for (const [key, value] of Object.entries(plan)) {
        process.stdout.write(`${key}=${value}\n`);
    }
}
