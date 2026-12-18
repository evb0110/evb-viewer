declare const __EVB_ANDROID_SHELL__: boolean;

export function isInstalledAndroidApp() {
    return typeof __EVB_ANDROID_SHELL__ !== 'undefined' && __EVB_ANDROID_SHELL__;
}
