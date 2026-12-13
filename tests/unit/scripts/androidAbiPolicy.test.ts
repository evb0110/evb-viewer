import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { ANDROID_BRIDGE_ABI_VERSION } from '@contracts/androidBridge';
import { WEB_STORAGE_SCHEMA } from '@contracts/webStorageSchema';
import { emitBridgeContract } from '@scripts/android/emitBridgeContract';
import locks from '../../../scripts/android/abi-locks.json';

describe('Android OTA compatibility locks', () => {
    it('requires a new bridge ABI for changed plugin methods or wire schemas', () => {
        const { storageSchema: _, ...bridge } = JSON.parse(emitBridgeContract());
        const digest = createHash('sha256').update(JSON.stringify(bridge)).digest('hex');
        expect(locks.bridge).toHaveProperty(String(ANDROID_BRIDGE_ABI_VERSION), digest);
    });

    it('requires a new write version on persisted store changes', () => {
        const hash = createHash('sha256');
        for (const file of [
            'packages/document-store/manifest.ts',
            'app/platform/browser-api/browserApiStorageKeys.ts',
            'app/platform/browser/browserRecentFilesStore.ts',
        ]) {
            hash.update(file).update('\0').update(readFileSync(file, 'utf8').replaceAll('\r\n', '\n')).update('\0');
        }
        expect(locks.storage).toHaveProperty(String(WEB_STORAGE_SCHEMA.writes), hash.digest('hex'));
        expect(WEB_STORAGE_SCHEMA.reads).toContain(WEB_STORAGE_SCHEMA.writes);
    });
});
