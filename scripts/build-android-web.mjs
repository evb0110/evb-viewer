#!/usr/bin/env node
import { readFileSync, rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { gzipSync } from 'node:zlib';
import { tsImport } from 'tsx/esm/api';
import { assertAndroidBundle } from './android/assertAndroidBundle.mjs';
import { assertNoUsageAnalyticsArtifacts, buildWorkspace, copyWorkspaceOutput } from './lib/clientShellBundle.mjs';
import { assertBrowserWasmMap } from './stage-browser-wasm.mjs';
import { assertTransferredWasmOutput } from './wasm-transfer.mjs';

const root = path.resolve(import.meta.dirname, '..');
const assets = path.join(root, 'android/app/src/main/assets');
const publicDir = path.join(assets, 'public');
const version =
    process.env.EVB_APP_VERSION?.trim().replace(/^v/u, '') || JSON.parse(readFileSync(path.join(root, 'package.json'), 'utf8')).version;
const consumeTransfer = process.argv.includes('--consume-wasm-transfer') || process.env.EVB_CONSUME_WASM_TRANSFER === '1';
const nuxtPublic = await buildWorkspace('android', version, consumeTransfer);
if (consumeTransfer) {
    assertTransferredWasmOutput(root, nuxtPublic);
}

// Keep the interactive browser cohorts used by Android WebView (omitting the
// unreachable threaded scan engine; Gradle packages libevb_engine.so separately).
const keys = assertBrowserWasmMap(root)
    .filter(({ android }) => android)
    .flatMap(({ members }) => members.map(({ key }) => key));
rmSync(publicDir, { recursive: true, force: true });
copyWorkspaceOutput(nuxtPublic, publicDir, new Set(keys));
const files = assertAndroidBundle(publicDir);
assertNoUsageAnalyticsArtifacts(publicDir, 'Android');

// The embedded bundle is covered by the APK signature, not an OTA signature.
const { ANDROID_BRIDGE_ABI_VERSION, ANDROID_MIN_WEBVIEW_MAJOR } = await tsImport('../packages/contracts/androidBridge.ts', import.meta.url);
const { WEB_STORAGE_SCHEMA } = await tsImport('../packages/contracts/webStorageSchema.ts', import.meta.url);
const manifest = {
    version,
    bridgeAbi: ANDROID_BRIDGE_ABI_VERSION,
    minWebViewMajor: ANDROID_MIN_WEBVIEW_MAJOR,
    storageSchema: WEB_STORAGE_SCHEMA,
    entry: 'index.html',
};
writeFileSync(path.join(assets, 'evb-web-manifest.json'), `${JSON.stringify(manifest, null, 2)}\n`);

const total = { bytes: 0, gzipBytes: 0 };
const wasm = { bytes: 0, gzipBytes: 0 };
for (const file of files) {
    const bytes = readFileSync(path.join(publicDir, file));
    const compressed = gzipSync(bytes).length;
    total.bytes += bytes.length;
    total.gzipBytes += compressed;
    if (file.startsWith('wasm/')) {
        wasm.bytes += bytes.length;
        wasm.gzipBytes += compressed;
    }
}
console.log('Android web bundle:', JSON.stringify({ version, files: files.length, total, wasm }));
