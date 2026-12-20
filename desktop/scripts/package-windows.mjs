import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { verifyAuthenticode } from '../../scripts/release/assert-windows-publisher.mjs';
import { readSystemDllPattern, verifyWindowsPeDependencies } from '../../scripts/release/windows-pe-dependencies.mjs';
import { requireSigningRunner } from '../../scripts/release/rehearsal/hostedRunner.ts';

export function windowsSigning(plan, env) {
    const publisher = plan.expected.windowsPublisher;
    if (env.CSC_LINK || env.CSC_KEY_PASSWORD) {
        throw new Error('Use the Windows-specific signing configuration only');
    }
    if (!publisher && !env.WIN_CSC_LINK && !env.WIN_CSC_KEY_PASSWORD) {
        return false;
    }
    if (!plan.direct || !publisher || !env.WIN_CSC_LINK || !env.WIN_CSC_KEY_PASSWORD) {
        throw new Error('Windows signing needs the enrolled publisher and both credentials');
    }
    requireSigningRunner(env, 'Windows', plan.identity, plan.version);
    return true;
}

function checkPublisher(file, plan) {
    const { SystemRoot, PATH, TEMP, TMP, PSModulePath } = process.env;
    verifyAuthenticode(file, plan.expected.windowsPublisher, { SystemRoot, PATH, TEMP, TMP, PSModulePath });
}

export function nativeSystemDllPattern() {
    const base = readSystemDllPattern(fileURLToPath(new URL('../../scripts/win-system-dll-pattern.sh', import.meta.url)));
    // M03 imports for DirectComposition, COM, ICU and UI Automation. All
    // ship with the Windows 10 floor. Only the GPUI executable needs them.
    return new RegExp(base.source + String.raw`|^(?:combase|dcomp|icuuc|uiautomationcore)\.dll$`, 'iu');
}

export function checkWindowsPayload(plan, payload) {
    const systemDllPattern = nativeSystemDllPattern();
    const check = (files) => verifyWindowsPeDependencies({ allowedMachines: [plan.arch], files, systemDllPattern });
    const errors = check(plan.files.map(([, name]) => path.join(payload, name)));
    // The launcher is copied outside the installation before an update. It
    // must load without relying on the app's private C++ runtime.
    if (plan.helper) {
        errors.push(...check([path.join(payload, plan.helper + '.exe')]));
    }
    if (errors.length) {
        throw new Error(errors.join('\n'));
    }
}

// --prepackaged skips the resource and signing pass on application files.
// Use the same signer as NSIS so the staged EXEs and the installer agree.
export async function prepareWindowsFiles({ plan, builder, stage, payload, app }) {
    const signed = windowsSigning(plan, process.env);
    const { editWindowsResources } = builder('./util/resEdit.js');
    const files = plan.files.map(([, name]) => name).filter((name) => name.endsWith('.exe'));
    for (const name of files) {
        const file = path.join(payload, name);
        await editWindowsResources({
            file,
            fileVersion: plan.version,
            productVersion: plan.version.split('-')[0],
            versionStrings: {
                CompanyName: 'Eugene Barsky',
                FileDescription: file === app ? plan.productName : name,
                OriginalFilename: name,
                ProductName: plan.productName,
                LegalCopyright: 'Copyright © 2026 Eugene Barsky',
            },
            ...(file === app && { iconPath: path.join(stage, 'icon.ico') }),
        });
    }
    if (!signed) {
        return undefined;
    }
    return async (info) => {
        const { WinPackager } = builder('./index.js');
        const packager = new WinPackager(info);
        for (const name of files) {
            const file = path.join(payload, name);
            if (!(await packager.signIf(file))) {
                throw new Error('No Windows signature produced for ' + name);
            }
            checkPublisher(file, plan);
        }
        return packager;
    };
}

export function verifyWindowsInstaller(plan, installers) {
    if (plan.expected.windowsPublisher) {
        checkPublisher(path.join(installers, plan.prefix + '-' + plan.version + '-' + plan.arch + '-setup.exe'), plan);
    }
}
