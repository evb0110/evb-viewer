import { readFile, rm, writeFile } from 'fs/promises';
import { join } from 'path';
import { app } from 'electron';
import { userInfo } from 'node:os';
import {
    DEFAULT_SETTINGS,
    migrateSettings,
    sanitizeSettings,
    UI_SCALE_PREFERENCE_ARGUMENT_PREFIX,
    UnsupportedSettingsSchemaError,
    type ISettingsRecoveryNotice,
} from '@contracts/settings';
import type { ISettingsData } from '@contracts/shared';
import { isErrnoException, isRecord } from '@contracts/runtimeGuards';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { atomicReplace, makeSiblingTempPath, recoverWindowsAtomicReplace } from '@electron/utils/atomicReplace';
import { quarantineCorruptFile } from '@electron/utils/quarantineCorruptFile';
import { sendPlatformEvent } from '@electron/utils/sendPlatformEvent';
import { syncCaptionTheme } from '@electron/window/titleBar';
import { getAllRegisteredAppWindows } from '@electron/window/registry';
import { SETTINGS_PLATFORM_FEATURE, type ISettingsEventMap } from '@contracts/settingsPlatformFeature';
import { setMainDiagnosticsPreference } from '@electron/features/diagnostics/public';
import { parseClientDiagnosticsPreference, type TClientDiagnosticsPreference } from '@contracts/diagnostics/diagnosticsPreference';
import { runtimeConfig } from '@electron/runtimeConfig';
import * as v from 'valibot';

const logger = createLogger('settings');
const STARTUP_TRACE_ENABLED = runtimeConfig.startupTrace;

let settingsCache: ISettingsData | null = null;
let settingsLoadPromise: Promise<ISettingsData | null> | null = null;
let settingsCacheGeneration = 0;
let settingsMutationQueue: Promise<unknown> = Promise.resolve();
let settingsRecoveryNotice: ISettingsRecoveryNotice | null = null;
// The user's latest diagnostics choice, recorded as soon as it reaches main.
// It wins over whatever an older queued write carries.
let consentIntent: {
    revision: number;
    preference: TClientDiagnosticsPreference | null;
} = {
    revision: 0,
    preference: null,
};

type TSettingsUpdateResult = Partial<ISettingsData> | undefined;
type TSettingsUpdater = (settings: ISettingsData) => TSettingsUpdateResult | Promise<TSettingsUpdateResult>;

// Version migration fills v1 defaults and retains stored extension keys.
const settingsFileSchema = v.pipe(
    v.unknown(),
    v.transform((value) => migrateSettings(value)),
);

/** A revocation takes effect immediately; a grant only once it is on disk. */
export function recordMainDiagnosticsConsentIntent(value: unknown) {
    const preference = parseClientDiagnosticsPreference(value);
    consentIntent = {
        revision: consentIntent.revision + 1,
        preference,
    };
    if (preference !== 'granted') {
        setMainDiagnosticsPreference(preference);
        if (settingsCache) {
            settingsCache = {
                ...settingsCache,
                clientDiagnosticsPreference: preference,
            };
        }
    }
    return consentIntent.revision;
}

function withLatestConsent(settings: ISettingsData): ISettingsData {
    return consentIntent.preference === null
        ? settings
        : migrateSettings({
              ...settings,
              clientDiagnosticsPreference: consentIntent.preference,
          });
}

function getStoragePath() {
    return join(app.getPath('userData'), 'settings.json');
}

function cloneSettings(settings: ISettingsData): ISettingsData {
    return { ...settings };
}

function applyElectronDefaults(settings: ISettingsData): ISettingsData {
    if (settings.authorName.trim()) {
        return settings;
    }
    try {
        const username = userInfo().username.trim();
        return username
            ? {
                  ...settings,
                  authorName: username,
              }
            : settings;
    } catch {
        return settings;
    }
}

function queueSettingsMutation<T>(mutation: () => Promise<T>) {
    const task = settingsMutationQueue.then(() => mutation());
    settingsMutationQueue = task.then(
        () => undefined,
        () => undefined,
    );
    return task;
}

async function writeSettingsAtomically(storagePath: string, settings: ISettingsData) {
    const tempPath = makeSiblingTempPath(storagePath);
    await writeFile(tempPath, JSON.stringify(settings, null, 2), 'utf-8');

    try {
        await atomicReplace(tempPath, storagePath);
    } catch (error) {
        await rm(tempPath, { force: true }).catch(() => {});
        throw error;
    }
}

function getDefaultSettings() {
    return applyElectronDefaults(sanitizeSettings(DEFAULT_SETTINGS));
}

async function recoverSettingsFromStorage(storagePath: string, reason: 'corrupt' | 'unsupported') {
    let quarantinePath: string | null = null;
    try {
        quarantinePath = await quarantineCorruptFile(storagePath);
        await writeSettingsAtomically(storagePath, getDefaultSettings());
        logger.warn('Quarantined settings', { reason, path: quarantinePath ?? storagePath });
    } catch (recoveryError) {
        logger.error(
            'Failed to recover settings',
            {
                code: 'MAIN_SETTINGS_OPERATION_FAILED',
                cause: recoveryError,
            },
            { reason, error: getErrorMessage(recoveryError) },
        );
    }
    settingsRecoveryNotice ??= {
        reason,
        ...(quarantinePath === null ? {} : { quarantinePath }),
    };
    return getDefaultSettings();
}

export function consumeSettingsRecoveryNotice() {
    const notice = settingsRecoveryNotice;
    settingsRecoveryNotice = null;
    return notice;
}

/** The stored settings, or null when the file exists but cannot be read. */
async function readSettingsFromStorage(storagePath: string): Promise<ISettingsData | null> {
    let content: string;
    try {
        content = await readFile(storagePath, 'utf-8');
    } catch (err) {
        if (isErrnoException(err) && err.code === 'ENOENT') {
            if (process.platform !== 'win32') {
                return getDefaultSettings();
            }
            try {
                if (!(await recoverWindowsAtomicReplace(storagePath))) {
                    return getDefaultSettings();
                }
                content = await readFile(storagePath, 'utf-8');
            } catch (recoveryErr) {
                if (isErrnoException(recoveryErr) && recoveryErr.code === 'ENOENT') {
                    return getDefaultSettings();
                }
                logger.error(
                    'Failed to read settings',
                    {
                        code: 'MAIN_SETTINGS_OPERATION_FAILED',
                        cause: recoveryErr,
                    },
                    { error: getErrorMessage(recoveryErr) },
                );
                settingsRecoveryNotice ??= { reason: 'unreadable' };
                return null;
            }
        } else {
            logger.error(
                'Failed to read settings',
                {
                    code: 'MAIN_SETTINGS_OPERATION_FAILED',
                    cause: err,
                },
                { error: getErrorMessage(err) },
            );
            // An EIO or a permission blip can be transient, and quarantining renames
            // the file away: one bad boot would become permanently lost settings.
            // Boot on defaults, leave the file alone, and let the next launch retry.
            settingsRecoveryNotice ??= { reason: 'unreadable' };
            return null;
        }
    }

    try {
        return applyElectronDefaults(v.parse(settingsFileSchema, JSON.parse(content) as unknown, { abortEarly: true }));
    } catch (err) {
        if (err instanceof UnsupportedSettingsSchemaError) {
            logger.error(
                'Failed to load settings',
                {
                    code: 'MAIN_SETTINGS_OPERATION_FAILED',
                    cause: err,
                },
                { error: getErrorMessage(err) },
            );
            return recoverSettingsFromStorage(storagePath, 'unsupported');
        }
        logger.error(
            'Failed to load settings',
            {
                code: 'MAIN_SETTINGS_OPERATION_FAILED',
                cause: err,
            },
            { error: getErrorMessage(err) },
        );
        return recoverSettingsFromStorage(storagePath, 'corrupt');
    }
}

export async function loadSettings(): Promise<ISettingsData> {
    const startedAt = Date.now();
    if (settingsCache) {
        if (STARTUP_TRACE_ENABLED) {
            logger.info('[startup] loadSettings cache hit', { elapsedMs: Date.now() - startedAt });
        }
        return cloneSettings(settingsCache);
    }

    if (settingsLoadPromise) {
        return cloneSettings(withLatestConsent((await settingsLoadPromise) ?? getDefaultSettings()));
    }

    const generation = settingsCacheGeneration;
    const storagePath = getStoragePath();
    const loadPromise = readSettingsFromStorage(storagePath);
    settingsLoadPromise = loadPromise;
    let parsed: ISettingsData;
    try {
        const stored = await loadPromise;
        // Defaults standing in for an unreadable file are never cached, so a
        // later write reads the file again instead of replacing it with them.
        parsed = stored ?? getDefaultSettings();
        if (stored !== null && generation === settingsCacheGeneration) {
            settingsCache = withLatestConsent(stored);
        }
    } finally {
        if (settingsLoadPromise === loadPromise) {
            settingsLoadPromise = null;
        }
    }
    if (STARTUP_TRACE_ENABLED) {
        logger.info('[startup] loadSettings file read complete', { elapsedMs: Date.now() - startedAt });
    }
    return cloneSettings(withLatestConsent(parsed));
}

// Main loads settings before it creates the first window; until then the
// renderer keeps its default and adopts the stored value from loadSettings.
export function encodeUiScalePreferenceArgument() {
    if (!settingsCache) {
        return [];
    }
    const encodedPreference = Buffer.from(JSON.stringify(settingsCache.uiScale), 'utf8').toString('base64url');
    return [`${UI_SCALE_PREFERENCE_ARGUMENT_PREFIX}${encodedPreference}`];
}

export function resetSettingsCacheAfterUserDataPathChange() {
    settingsCacheGeneration += 1;
    settingsCache = null;
    settingsLoadPromise = null;
    settingsRecoveryNotice = null;
}

/** Seeds the cache from a validated startup read so the primary instance avoids re-reading settings.json. */
export function seedSettingsCache(settings: ISettingsData) {
    if (settingsCache !== null || settingsLoadPromise !== null) {
        return;
    }
    settingsCache = withLatestConsent(applyElectronDefaults(migrateSettings(cloneSettings(settings))));
}

// Every window that shows the app gets each committed write, the saving one
// included, in commit order: a renderer adopts a key only where it has no unsaved
// edit, and the owner is the only place that writes settings.json.
function broadcastCommittedSettings(settings: ISettingsData) {
    for (const window of getAllRegisteredAppWindows()) {
        syncCaptionTheme(window, settings.theme === 'dark');
        sendPlatformEvent<ISettingsEventMap, typeof SETTINGS_PLATFORM_FEATURE.eventChannels.onChanged>(
            window,
            SETTINGS_PLATFORM_FEATURE.eventChannels.onChanged,
            settings,
            (error) => logger.debug('Failed to send settings change', { error: getErrorMessage(error) }),
        );
    }
}

export async function updateSettings(
    mutate: TSettingsUpdater,
    options: { diagnosticsConsentRevision?: number } = {},
): Promise<ISettingsData> {
    return queueSettingsMutation(async () => {
        const generation = settingsCacheGeneration;
        const storagePath = getStoragePath();
        if (!settingsCache) {
            await loadSettings();
        }
        if (!settingsCache) {
            // A grant this change carried never reached disk; a later save
            // must not write it either, so the stored choice stands.
            if (consentIntent.preference === 'granted' && options.diagnosticsConsentRevision === consentIntent.revision) {
                consentIntent = {
                    revision: consentIntent.revision + 1,
                    preference: null,
                };
            }
            throw new Error('Settings could not be read, so the change was not saved over them');
        }
        const current = cloneSettings(settingsCache);
        const draft = cloneSettings(current);
        const mutationResult = await mutate(draft);
        let next = migrateSettings(
            isRecord(mutationResult)
                ? {
                      ...draft,
                      ...mutationResult,
                  }
                : draft,
        );
        let consentRevision = options.diagnosticsConsentRevision;
        if (consentRevision === undefined && next.clientDiagnosticsPreference !== current.clientDiagnosticsPreference) {
            consentRevision = recordMainDiagnosticsConsentIntent(next.clientDiagnosticsPreference);
        }
        // A choice made while this write was in flight is written after it.
        try {
            for (;;) {
                const revision = consentIntent.revision;
                next = withLatestConsent(next);
                await writeSettingsAtomically(storagePath, next);
                if (revision === consentIntent.revision) {
                    break;
                }
            }
        } catch (error) {
            if (
                next.clientDiagnosticsPreference === 'granted' &&
                consentRevision !== undefined &&
                consentRevision === consentIntent.revision
            ) {
                recordMainDiagnosticsConsentIntent(current.clientDiagnosticsPreference);
            }
            throw error;
        }
        setMainDiagnosticsPreference(next.clientDiagnosticsPreference);
        if (generation === settingsCacheGeneration) {
            settingsCache = next;
            broadcastCommittedSettings(next);
        }
        return cloneSettings(next);
    });
}
