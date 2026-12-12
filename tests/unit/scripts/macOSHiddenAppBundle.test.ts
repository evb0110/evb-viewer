import { existsSync, mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { preparePackagedAutomationLaunch, removeMacOSAutomationCopyRecords } from '@scripts/release/preparePackagedAutomationLaunch';

describe.skipIf(process.platform !== 'darwin')('macOS hidden bundle launch contract', () => {
    const roots: string[] = [];
    afterEach(() => {
        vi.unstubAllEnvs();
        for (const root of roots.splice(0)) {
            rmSync(root, {
                recursive: true,
                force: true,
            });
        }
    });

    function fixture() {
        const root = mkdtempSync(join(tmpdir(), 'evb-hidden-bundle-test-'));
        roots.push(root);
        // Record cleanup at prepare reads the home directory, so keep it inside this test's root.
        mkdirSync(join(root, 'home', 'Library'), { recursive: true });
        vi.stubEnv('HOME', join(root, 'home'));
        const sourceAppPath = join(root, 'source', 'Example.app');
        mkdirSync(join(sourceAppPath, 'Contents', 'MacOS'), { recursive: true });
        writeFileSync(join(sourceAppPath, 'Contents', 'MacOS', 'Example'), 'fixture executable');
        const infoPlistPath = join(sourceAppPath, 'Contents', 'Info.plist');
        writeFileSync(
            infoPlistPath,
            '<?xml version="1.0" encoding="UTF-8"?>' +
                '<plist version="1.0"><dict>' +
                '<key>CFBundleExecutable</key><string>Example</string>' +
                '<key>CFBundleIdentifier</key><string>com.example.fixture</string>' +
                '</dict></plist>',
        );
        return {
            sourceAppPath,
            destinationRoot: join(root, 'automation'),
            infoPlistPath,
        };
    }

    it('rejects copying into the source app and rejects non-bundle launch paths', () => {
        const options = fixture();
        const nestedWorkDirectory = join(options.sourceAppPath, '..cache', 'new-run');
        expect(() =>
            preparePackagedAutomationLaunch({
                executablePath: join(options.sourceAppPath, 'Contents', 'MacOS', 'Example'),
                workDirectory: options.sourceAppPath,
            }),
        ).toThrow(/outside the source app/u);
        expect(() =>
            preparePackagedAutomationLaunch({
                executablePath: join(options.sourceAppPath, 'Contents', 'MacOS', 'Example'),
                workDirectory: nestedWorkDirectory,
            }),
        ).toThrow(/outside the source app/u);
        expect(existsSync(join(options.sourceAppPath, '..cache'))).toBe(false);
        expect(() =>
            preparePackagedAutomationLaunch({
                executablePath: '/tmp/raw-electron',
                workDirectory: options.destinationRoot,
            }),
        ).toThrow(/inside a .app/u);
    });
});

describe('macOS copy records', () => {
    const roots: string[] = [];
    afterEach(() => {
        vi.restoreAllMocks();
        for (const root of roots.splice(0)) {
            rmSync(root, {
                recursive: true,
                force: true,
            });
        }
    });

    function plantRecord(path: string) {
        mkdirSync(dirname(path), { recursive: true });
        writeFileSync(path, 'record');
    }

    it('removes only the owned copy records and preserves concurrent copies', () => {
        const library = mkdtempSync(join(tmpdir(), 'evb-copy-records-test-'));
        roots.push(library);
        const recent = join(
            library,
            'Application Support',
            'com.apple.sharedfilelist',
            'com.apple.LSSharedFileList.ApplicationRecentDocuments',
        );
        const copyIdentifier = 'com.evb.viewer.automation-44444444';
        const folderRecord = join(library, 'Caches', copyIdentifier);
        mkdirSync(folderRecord, { recursive: true });
        writeFileSync(join(folderRecord, 'cache.db'), 'record');
        const removed = [
            folderRecord,
            join(library, 'Preferences', `${copyIdentifier}.plist`),
            join(library, 'Saved Application State', `${copyIdentifier}.savedState`),
            join(library, 'HTTPStorages', copyIdentifier),
            join(library, 'WebKit', `${copyIdentifier}.helper`),
            join(library, 'Application Support', copyIdentifier),
            join(recent, `${copyIdentifier}.sfl4`),
            join(recent, `${copyIdentifier}.helper.sfl4`),
        ];
        const kept = [
            join(library, 'Preferences', 'com.evb.viewer.plist'),
            join(library, 'Caches', 'com.evb.viewer'),
            join(library, 'Saved Application State', 'com.evb.viewer.savedState'),
            join(library, 'Application Support', 'com.evb.viewer'),
            join(recent, 'com.evb.viewer.sfl4'),
            join(recent, 'com.evb.viewer.helper.sfl4'),
            join(library, 'Preferences', 'com.evb.viewer.automation-11111111.plist'),
            join(library, 'Caches', 'com.evb.viewer.automation-22222222'),
            join(library, 'Saved Application State', 'com.evb.viewer.automation-33333333.savedState'),
            join(library, 'HTTPStorages', 'com.evb.viewer.automation-55555555'),
            join(library, 'WebKit', 'com.evb.viewer.automation-66666666.helper'),
            join(library, 'Application Support', 'com.evb.viewer.automation-77777777'),
            join(recent, 'com.evb.viewer.automation-88888888.helper.sfl4'),
            join(library, 'Preferences', 'com.evb.viewer.automation-5555555.plist'),
            join(library, 'Preferences', 'com.evb.viewer.automation-666666666.plist'),
            join(library, 'Preferences', 'com.evb.viewer.dev.automation-77777777.plist'),
            join(library, 'Preferences', 'com.example.fixture.automation-88888888.plist'),
            join(library, 'Caches', 'SomeApp', 'com.evb.viewer.automation-99999999'),
            join(library, 'Application Support', 'Vendor', 'com.evb.viewer.automation-10101010'),
            join(library, 'Containers', 'com.evb.viewer.automation-11111112'),
        ];
        for (const path of [...removed.slice(1), ...kept]) {
            plantRecord(path);
        }
        removeMacOSAutomationCopyRecords('com.evb.viewer.automation-44444444', library);
        expect(removed.filter((path) => existsSync(path))).toEqual([]);
        expect(kept.filter((path) => !existsSync(path))).toEqual([]);
    });
});
