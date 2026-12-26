import { execFileSync, spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, existsSync, symlinkSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { notarizeMacDmgArtifacts } from '../../scripts/release/notarize-macos-dmgs.mjs';
import { requireSigningRunner } from '../../scripts/release/rehearsal/hostedRunner.ts';
import { LOCALE_CODES } from '../../packages/i18n-core/localeCodes.ts';

const launcherId = 'com.evb.viewer.legacy-launch';
const framework = 'Contents/Frameworks/Squirrel.framework';

// Squirrel.Mac re-execs the old resource path in the *new* app after
// replacement. Keep both paths to one signed, launch-only executable.
export function stageLegacyLauncher(app, source, version, plist) {
    const bundle = path.join(app, framework);
    const current = path.join(bundle, 'Versions/A');
    const resources = path.join(current, 'Resources');
    mkdirSync(resources, { recursive: true });
    copyFileSync(source, path.join(current, 'Squirrel'));
    writeFileSync(
        path.join(resources, 'Info.plist'),
        plist.build({
            CFBundleIdentifier: launcherId,
            CFBundleExecutable: 'Squirrel',
            CFBundlePackageType: 'FMWK',
            CFBundleShortVersionString: version,
            CFBundleVersion: version,
        }),
    );
    symlinkSync('A', path.join(bundle, 'Versions/Current'));
    symlinkSync('Versions/Current/Squirrel', path.join(bundle, 'Squirrel'));
    symlinkSync('Versions/Current/Resources', path.join(bundle, 'Resources'));
    symlinkSync('../Squirrel', path.join(resources, 'ShipIt'));
    return bundle;
}

export function macDmgOptions(shipping, artwork) {
    // Finder takes its window size from the background. Keep Stable's layout
    // together without inheriting its volume icon or updater settings. ULMO
    // (LZMA) opens on macOS 10.15 and later, below the app's own minimum.
    const { contents, iconSize } = shipping.dmg;
    return { format: 'ULMO', contents, iconSize, background: path.join(artwork, 'dmg-background.png'), writeUpdateInfo: false };
}

export function macBundleInfo(plan, shipping) {
    return {
        CFBundleDisplayName: plan.productName,
        CFBundleName: plan.productName,
        CFBundleExecutable: plan.executable,
        CFBundleIconFile: 'icon.icns',
        CFBundleIdentifier: plan.appId,
        CFBundlePackageType: 'APPL',
        CFBundleShortVersionString: plan.version,
        CFBundleVersion: plan.version,
        // macOS shows its own windows, such as Open, Save and Print, in a language
        // the bundle names. Without a list they are English for everyone. Its name
        // for European Portuguese is pt-PT.
        CFBundleDevelopmentRegion: 'en',
        CFBundleLocalizations: LOCALE_CODES.map((locale) => (locale === 'pt' ? 'pt-PT' : locale)),
        LSMinimumSystemVersion: shipping.mac.minimumSystemVersion,
        NSHighResolutionCapable: true,
        // EVB Viewer keeps the rank its Electron versions had. Finder offers Next
        // under Open With: Alternate never takes the default from another viewer.
        CFBundleDocumentTypes: shipping.fileAssociations.map(({ ext, role }) => ({
            CFBundleTypeName: ext,
            CFBundleTypeExtensions: [ext],
            CFBundleTypeRole: role,
            CFBundleTypeIconFile: 'icon.icns',
            LSHandlerRank: plan.expected.distribution === 'stable' ? 'Default' : 'Alternate',
        })),
        // Without Stable's DjVu type no app can become the DjVu default.
        UTImportedTypeDeclarations: shipping.mac.extendInfo.UTImportedTypeDeclarations,
    };
}

export function selectDeveloperId(identities, team) {
    const matches = [...identities.matchAll(/\)\s+([a-fA-F0-9]{40})\s+"Developer ID Application: [^"\r\n]+ \(([A-Z0-9]{10})\)"/gu)].filter(
        ([, , id]) => id === team,
    );
    if (matches.length !== 1) {
        throw new Error('Expected one Developer ID Application certificate for the pinned team');
    }
    return matches[0][1];
}

function run(tool, args) {
    const result = spawnSync(tool, args, { encoding: 'utf8', timeout: 35 * 60 * 1000 });
    if (result.status !== 0) {
        // Avoid echoing the command line or notary credentials.
        throw new Error(tool + ' failed (' + (result.status ?? result.signal ?? result.error?.code) + ')');
    }
    return result.stdout + result.stderr;
}

function developerId(plan) {
    requireSigningRunner(process.env, 'macOS', plan.identity, plan.version);
    return selectDeveloperId(run('security', ['find-identity', '-v', '-p', 'codesigning']), plan.expected.macTeam);
}

const helperId = (plan) => plan.appId + '.update-helper';

// Only EVB Viewer itself replaces an Electron app.
function checkLegacyLauncher(plan, app) {
    const present = ['', 'Resources/ShipIt', 'Versions/A/Resources/ShipIt'].map((file) => existsSync(path.join(app, framework, file)));
    if (present.some((found) => found !== Boolean(plan.legacyLauncher))) {
        throw new Error('The Electron update bridge belongs in EVB Viewer and nowhere else');
    }
}

function verifyBundle(plan, app) {
    const check = (file, id) => {
        run('codesign', ['--verify', '--strict', '--deep', file]);
        const details = run('codesign', ['-dv', '--verbose=4', file]);
        if (
            !details.split('\n').includes('Identifier=' + id) ||
            !details.split('\n').includes('TeamIdentifier=' + plan.expected.macTeam) ||
            !/^Authority=Developer ID Application:/mu.test(details) ||
            !/^CodeDirectory .*\bruntime\b/mu.test(details)
        ) {
            throw new Error('Wrong native code identity or runtime for ' + id);
        }
        const hash = /^CDHash=([0-9a-f]+)$/mu.exec(details)?.[1];
        if (!hash) {
            throw new Error('Missing code directory hash for ' + id);
        }
        return hash;
    };
    const hash = check(app, plan.appId);
    check(path.join(app, 'Contents', 'MacOS', plan.helper), helperId(plan));
    checkLegacyLauncher(plan, app);
    if (plan.legacyLauncher) {
        check(path.join(app, framework), launcherId);
    }
    run('xcrun', ['stapler', 'validate', app]);
    run('spctl', ['--assess', '--type', 'execute', app]);
    return hash;
}

export function prepareMacBundle({ plan, bin, stage, prepackaged, resources, payload, shipping, builder }) {
    copyFileSync(path.join(stage, 'icon.icns'), path.join(resources, 'icon.icns'));
    writeFileSync(path.join(prepackaged, 'Contents', 'Info.plist'), builder('plist').build(macBundleInfo(plan, shipping)));
    const bridge =
        plan.legacyLauncher && stageLegacyLauncher(prepackaged, path.join(bin, plan.legacyLauncher), plan.version, builder('plist'));
    checkLegacyLauncher(plan, prepackaged);
    if (!plan.signed) {
        execFileSync('codesign', ['--force', '--deep', '--sign', '-', prepackaged], { stdio: 'inherit' });
        return;
    }
    const identity = developerId(plan);
    const { APPLE_API_KEY: key, APPLE_API_KEY_ID: keyId, APPLE_API_ISSUER: issuer } = process.env;
    if (!key || !keyId || !issuer) {
        throw new Error('Missing notarization credentials');
    }
    const sign = (file, identifier) =>
        run('codesign', ['--force', '--sign', identity, '--options', 'runtime', '--timestamp', '--identifier', identifier, file]);
    // Sign inside out, then notarize the finished bundle before either archive.
    for (const [, name] of plan.files) {
        if (name !== plan.executable) {
            sign(path.join(payload, name), name === plan.helper ? helperId(plan) : plan.appId + '.' + name);
        }
    }
    if (bridge) {
        sign(bridge, launcherId);
    }
    sign(prepackaged, plan.appId);
    const submission = path.join(stage, 'notarize.zip');
    run('ditto', ['-c', '-k', '--keepParent', prepackaged, submission]);
    const result = run('xcrun', [
        'notarytool',
        'submit',
        submission,
        '--key',
        key,
        '--key-id',
        keyId,
        '--issuer',
        issuer,
        '--wait',
        '--timeout',
        '30m',
        '--output-format',
        'json',
    ]);
    if (JSON.parse(result).status !== 'Accepted') {
        throw new Error('Apple did not accept the native app for notarization');
    }
    run('xcrun', ['stapler', 'staple', prepackaged]);
    verifyBundle(plan, prepackaged);
}

export function verifyMacPackages({ plan, installers, prepackaged, stage, root }) {
    const identity = developerId(plan);
    const result = notarizeMacDmgArtifacts({
        projectRoot: root,
        artifactsDir: installers,
        env: { ...process.env, CSC_NAME: identity },
    });
    if (result.skipped || result.processed !== 1) {
        throw new Error('Expected exactly one signed, notarized DMG');
    }
    const hash = verifyBundle(plan, prepackaged);
    const verifyCopy = (dir) => {
        if (verifyBundle(plan, path.join(dir, path.basename(prepackaged))) !== hash) {
            throw new Error('The packaged bundle differs from the signed application');
        }
    };
    const base = path.join(installers, plan.prefix + '-' + plan.version + '-' + plan.arch);
    const extracted = path.join(stage, 'zip-check');
    run('ditto', ['-x', '-k', base + '.zip', extracted]);
    verifyCopy(extracted);
    const mount = path.join(stage, 'dmg-check');
    mkdirSync(mount);
    run('hdiutil', ['attach', '-readonly', '-nobrowse', '-noautoopen', '-mountpoint', mount, base + '.dmg']);
    try {
        verifyCopy(mount);
    } finally {
        run('hdiutil', ['detach', mount]);
    }
}
