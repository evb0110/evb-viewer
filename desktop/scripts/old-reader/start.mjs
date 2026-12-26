#!/usr/bin/env node
// Starts the frozen Electron app on a profile and a state folder the native app wrote, as going back to it does:
// it reads its profile files, claims the last session, collects stale documents, and then writes each file once.
// The last line of the output is a JSON report that `desktop/src/store/installed/tests/way_back.rs` checks.
//
//   EVB_OLD_READER_USER_DATA=PROFILE EVB_APP_STATE_DIR=STATE \
//     node --import ./desktop/scripts/old-reader/register.mjs desktop/scripts/old-reader/start.mjs
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { isDeepStrictEqual } from 'node:util';
import {
    checkpoints,
    createScanCleanupSettingsStore,
    ensureSecurePersistentLocalMcpToken,
    getAssistantInstanceConfigs,
    initializeAppTempNamespace,
    keptOriginals,
    recentFiles,
    settings,
    store,
} from './generated/app.mjs';

const profile = process.env.EVB_OLD_READER_USER_DATA;
if (!profile || !process.env.EVB_APP_STATE_DIR) {
    throw new Error('a profile and a state folder are required');
}
// As the app does first: the profile's path names its folder in the state folder.
initializeAppTempNamespace(profile);
const place = (name) => path.join(profile, ...name.split('/'));
const json = (name) => (existsSync(place(name)) ? JSON.parse(readFileSync(place(name), 'utf8')) : null);
const isContainer = (value) => typeof value === 'object' && value !== null;

/** The path of every field of `before` that `after` lacks or has with another value. */
function changes(before, after, at = '') {
    if (before === null && at === '') {
        return []; // The native app wrote no such file.
    }
    if (isContainer(before) && isContainer(after) && Array.isArray(before) === Array.isArray(after)) {
        return Object.keys(before).flatMap((key) => changes(before[key], after[key], at ? `${at}.${key}` : key));
    }
    return isDeepStrictEqual(before, after) ? [] : [at];
}

const names = ['settings.json', 'recentFiles.json', 'scan-cleanup-settings.json', 'kept-original-notices.json', 'assistant/providers.json'];
const native = Object.fromEntries(names.map((name) => [name, json(name)]));
const nativeToken = existsSync(place('agent-mcp/bearer-token')) ? readFileSync(place('agent-mcp/bearer-token'), 'utf8') : null;
const scanStore = createScanCleanupSettingsStore({ filePath: place('scan-cleanup-settings.json') });

const read = {};
const loaded = await settings.loadSettings();
read['settings.json'] = changes(native['settings.json'], loaded);
const recent = await recentFiles.readRecentFilesData();
read['recentFiles.json'] = changes(native['recentFiles.json'], recent);
const scan = await scanStore.get();
read['scan-cleanup-settings.json'] = changes(native['scan-cleanup-settings.json'], scan);
const accounts = await getAssistantInstanceConfigs();
read['assistant/providers.json'] = (native['assistant/providers.json']?.instances ?? []).flatMap((instance) =>
    changes(
        instance,
        accounts.find((account) => account.id === instance.id),
        instance.id,
    ),
);
const kept = {};
for (const file of recent.files) {
    kept[file.originalPath] = (await keptOriginals.findKeptOriginal(file.originalPath)) ?? null;
}
const token = nativeToken === null ? null : await ensureSecurePersistentLocalMcpToken(profile);

const claimed = await checkpoints.claimWorkspaceCheckpoint(1);
const collected = await store.collectStaleDocuments();

// One edit of each file, so the fields a rewrite drops show too.
await settings.updateSettings((current) => ({ ...current, theme: current.theme === 'dark' ? 'light' : 'dark' }));
await scanStore.update({ settingsPatch: { crop: !scan.settings.crop } });
if (recent.files[0]) {
    await recentFiles.addRecentFile(recent.files[0].originalPath);
}
const rewritten = Object.fromEntries(names.map((name) => [name, changes(native[name], json(name))]));

console.log(
    JSON.stringify({
        settingsNotice: settings.consumeSettingsRecoveryNotice(),
        scanRepaired: scan.repaired === true,
        read,
        rewritten,
        kept,
        tokenKept: token === nativeToken?.trim(),
        tabs: claimed?.tabs ?? [],
        collected,
    }),
);
process.exit(0);
