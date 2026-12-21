import { fileURLToPath } from 'node:url';
import { MSVC_RUNTIME_DLL_PATTERN, readSystemDllPattern } from '../../scripts/release/windows-pe-dependencies.mjs';

export function nativeSystemDllPattern() {
    const base = readSystemDllPattern(fileURLToPath(new URL('../../scripts/win-system-dll-pattern.sh', import.meta.url)));
    // M03 imports for DirectComposition, COM, ICU and UI Automation. All
    // ship with the Windows 10 floor. Only the GPUI executable needs them.
    return new RegExp(base.source + String.raw`|^(?:combase|dcomp|icuuc|uiautomationcore)\.dll$`, 'iu');
}

/**
 * Returns imported Windows DLL names rejected by the single native Windows
 * system DLL policy (`nativeSystemDllPattern()` minus MSVC redistributables).
 * @param {readonly string[]} libraries
 * @returns {string[]}
 */
export function findRejectedWindowsDlls(libraries) {
    const pattern = nativeSystemDllPattern();
    return [...new Set(libraries.filter((name) => MSVC_RUNTIME_DLL_PATTERN.test(name) || !pattern.test(name)))].sort();
}
