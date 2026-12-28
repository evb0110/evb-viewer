// Shared by the desktop Cargo exporter and the CI lane planner.
// Keep this at the root so both scripts-only and desktop-only checkouts include it.
export const shellInputs = [
    'desktop-shell-inputs.ts',
    'LICENSE',
    'THIRD_PARTY_NOTICES.md',
    'packages/i18n-app/messages/**',
    'packages/i18n-app/locales.ts',
    'packages/i18n-core/**',
    'packages/contracts/readerCommands.ts',
    'packages/contracts/ocrLanguages.ts',
    'packages/contracts/nativePdfMutationAdmission.ts',
    'packages/contracts/nativePdfIdentityBindings.ts',
    'packages/contracts/timestamps.ts',
    'packages/contracts/runtimeGuards.ts',
] as const satisfies readonly string[];
