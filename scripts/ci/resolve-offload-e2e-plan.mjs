#!/usr/bin/env node

import { existsSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { listRequiredElectronE2ELanes, planElectronE2EShards } from '../electron-e2e-lanes.mjs';
import { listEsbuildOnlyBrowserSpecs, listNuxtAppBrowserSpecs } from '../lib/browser-integration-shards.mjs';

/**
 * Extra apt package implied by each specialized Electron E2E apt group beyond
 * the base `pdf` group (`poppler-utils qpdf`).
 */
const EXTRA_PACKAGE_BY_APT_GROUP = Object.freeze({
    pdf: null,
    'pdf-ffmpeg': 'ffmpeg',
    'pdf-imagemagick': 'imagemagick',
    'pdf-xdotool': 'xdotool',
});

/**
 * Resolves the exact setup and execution plan for `.github/workflows/offload.yml`'s
 * `e2e_targeted` job using the repository's own shard and spec planners so
 * `offload.yml` stays in sync with `ci.yml`.
 *
 * @param {{
 *   suite: string,
 *   filter?: string,
 *   fileExists?: (relativePath: string) => boolean,
 * }} input
 */
export function resolveOffloadE2EPlan({ suite, filter = '', fileExists = (relativePath) => existsSync(relativePath) }) {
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

    if (suite === 'electron-e2e') {
        if (!trimmedFilter) {
            throw new Error('suite=electron-e2e requires a registered lane or spec path in filter.');
        }
        const requiredLanes = new Set(listRequiredElectronE2ELanes().map(({ name }) => name));
        let electronProject = '';
        let electronSpec = '';
        if (requiredLanes.has(trimmedFilter)) {
            electronProject = trimmedFilter;
        } else {
            const match = /^tests\/e2e\/electron\/([a-z0-9-]+)\/[^/]+\.e2e\.test\.ts$/u.exec(trimmedFilter);
            const lane = match ? `e2e-${match[1]}` : '';
            if (lane && requiredLanes.has(lane) && fileExists(trimmedFilter)) {
                electronProject = lane;
                electronSpec = trimmedFilter;
            } else {
                throw new Error(`Unknown headless Electron E2E lane or spec: ${trimmedFilter} (lanes: ${[...requiredLanes].join(', ')})`);
            }
        }

        const shards = planElectronE2EShards([electronProject]);
        const relevantShards = electronSpec ? shards.filter((shard) => shard.files.includes(electronSpec)) : shards;
        const activeShards = relevantShards.length > 0 ? relevantShards : shards;

        const aptGroups = [...new Set(activeShards.map((shard) => shard.aptGroup))];
        const primaryAptGroup = aptGroups.find((group) => group !== 'pdf') ?? 'pdf';
        const extraPackages = new Set();
        for (const group of aptGroups) {
            if (group === primaryAptGroup) {
                continue;
            }
            const extra = EXTRA_PACKAGE_BY_APT_GROUP[group];
            if (extra) {
                extraPackages.add(extra);
            }
        }
        const needsTessdata = activeShards.some((shard) => shard.needsTessdata);

        return {
            needs_node: 'true',
            needs_strict_build: 'true',
            needs_chromium: 'false',
            needs_electron: 'true',
            needs_tessdata: needsTessdata ? 'true' : 'false',
            apt_group: primaryAptGroup,
            extra_apt_packages: [...extraPackages].sort().join(' '),
            browser_mode: '',
            electron_project: electronProject,
            electron_spec: electronSpec,
        };
    }

    throw new Error(
        `Unknown e2e-targeted suite: ${suite} (expected electron-e2e, browser-integration, scan-cleanup-export, or scan-cleanup-native)`,
    );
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
