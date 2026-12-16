import { PDF_LOSSLESS_OPTIMIZE_MIN_BYTES } from '@pdf-core/pdfConformanceHelpers';
function integer(raw: string | undefined, fallback: number, minimum: number, maximum?: number, clampMaximum = true) {
    if (!raw) {
        return fallback;
    }

    const parsed = Number.parseInt(raw, 10);
    if (!Number.isFinite(parsed) || parsed < minimum) {
        return fallback;
    }
    if (typeof maximum === 'number' && parsed > maximum) {
        return clampMaximum ? maximum : fallback;
    }
    return parsed;
}

const FILE_LOG_DIR_ARG_PREFIX = '--evb-file-log-dir=';

function readCliOption(prefix: string): string | undefined {
    for (let index = process.argv.length - 1; index >= 0; index -= 1) {
        const arg = process.argv[index];
        if (typeof arg === 'string' && arg.startsWith(prefix)) {
            const value = arg.slice(prefix.length).trim();
            if (value.length > 0) {
                return value;
            }
        }
    }
    return undefined;
}

function boolean(raw: string | undefined, fallback = false) {
    return raw === undefined || raw === '' ? fallback : raw === '1';
}

export const runtimeConfig = {
    get allowMultipleAutomationSessions() {
        return boolean(process.env.EVB_ALLOW_MULTI_AUTOMATION_SESSIONS);
    },
    get appTempNamespace() {
        // unset; per-process namespace shared with workers and child tools
        return process.env.EVB_APP_TEMP_NAMESPACE?.trim().toLowerCase();
    },
    get automationBootstrapDevProfile() {
        // false; seed one isolated automation profile from dev recents
        return boolean(process.env.EVB_AUTOMATION_BOOTSTRAP_DEV_PROFILE);
    },
    get automationEnableRendererFileOpenHelper() {
        // false; expose the renderer harness hooks (file open, update status, menu items)
        return boolean(process.env.EVB_ENABLE_RENDERER_FILE_OPEN_HELPER);
    },
    get automationRendererHooksEnabled() {
        // false; only an isolated automation session that asked for the renderer harness hooks
        return Boolean(this.automationUserDataDir && this.automationSessionName && this.automationEnableRendererFileOpenHelper);
    },
    get automationHideWindow() {
        // follows no-focus when unset; keep hidden automation renderers active
        return boolean(process.env.EVB_AUTOMATION_HIDE_WINDOW, this.automationNoFocus);
    },
    get automationNoFocus() {
        return boolean(process.env.EVB_AUTOMATION_NO_FOCUS);
    },
    get automationSessionName() {
        return process.env.EVB_AUTOMATION_SESSION_NAME?.trim();
    },
    get automationUserDataDir() {
        return process.env.EVB_AUTOMATION_USER_DATA_DIR?.trim();
    },
    get automationWaitRendererReady() {
        return boolean(process.env.EVB_WAIT_RENDERER_READY);
    },
    get buildGitSha() {
        // empty; embed the source revision in diagnostics when the build supplies it
        return process.env.EVB_BUILD_GIT_SHA?.trim() ?? '';
    },
    get builtRenderer() {
        // false; serve the generated renderer in an unpackaged run
        return boolean(process.env.EVB_BUILT_RENDERER);
    },
    get fileLogDir() {
        // unset; use the per-user Electron logs directory. Honor --evb-file-log-dir=<path>
        // as a CLI fallback because macOS LaunchServices App Translocation strips --env.
        return process.env.EVB_FILE_LOG_DIR?.trim() || readCliOption(FILE_LOG_DIR_ARG_PREFIX);
    },
    get logStdout() {
        // disabled; enable NDJSON mirroring only when requested by the launcher
        return process.env.EVB_LOG_STDOUT === 'ndjson';
    },
    get logStdoutLevel() {
        // info; set the minimum level for launcher NDJSON output
        return process.env.EVB_LOG_STDOUT_LEVEL;
    },
    mcpPort(isPackaged: boolean) {
        return integer(process.env.EVB_MCP_PORT, isPackaged ? 38671 : 38672, 1, 65535, false);
    },
    get mcpToken() {
        // unset; use the configured token before generating a profile token
        return process.env.EVB_MCP_TOKEN?.trim();
    },
    get ocrModelDownloadConcurrency() {
        // 0 means tier default (1 low, 3 otherwise); bound simultaneous model downloads
        const raw = process.env.EVB_OCR_MODEL_DOWNLOAD_CONCURRENCY;
        return raw === undefined ? 0 : integer(raw, 0, 1, 8);
    },
    get optimizeAppendExtents(): 'off' | 'pilot' | 'simulate-clone-miss' {
        // Linux uses extents after a forced-clone capability miss. 'off' keeps full-file staging.
        // 'simulate-clone-miss' exercises extents on every platform for tests.
        const raw = process.env.EVB_OPTIMIZE_APPEND_EXTENTS?.trim();
        if (raw === 'simulate-clone-miss') {
            return raw;
        }
        return raw === '1' || (raw === undefined && process.platform === 'linux') ? 'pilot' : 'off';
    },
    get pdfPageOpsPath() {
        // unset; let native tool discovery choose the page operations tool
        return process.env.EVB_PDF_PAGE_OPS_PATH?.trim();
    },
    get serverPath() {
        // /electron; route the development renderer request
        return process.env.EVB_SERVER_PATH;
    },
    get serverPort() {
        return integer(process.env.EVB_SERVER_PORT, 3235, 1);
    },
    get startupTrace() {
        return boolean(process.env.EVB_STARTUP_TRACE);
    },
    get usagePingDisabled() {
        return boolean(process.env.EVB_USAGE_PING_DISABLED);
    },
    get usagePingEndpoint() {
        return process.env.EVB_USAGE_PING_ENDPOINT?.trim();
    },
    get usagePingWebsiteId() {
        return process.env.EVB_USAGE_PING_WEBSITE_ID?.trim();
    },
    get test() {
        return {
            get e2eOpenDialogPath() {
                // unset; answer the native open dialog in automation
                return process.env.EVB_E2E_OPEN_DIALOG_PATH?.trim();
            },
            get e2eOpenImagePath() {
                // unset; provide the image opened by the stamp-picker E2E
                return process.env.EVB_E2E_OPEN_IMAGE_PATH?.trim();
            },
            get e2eSaveDialogPath() {
                // unset; answer the native save dialog in automation
                return process.env.EVB_E2E_SAVE_DIALOG_PATH?.trim();
            },
            get e2eUpdateFeedUrl() {
                // unset; loopback HTTP update feed URL for unpackaged Electron E2E
                return process.env.EVB_E2E_UPDATE_FEED_URL?.trim();
            },
            get holdDjvuOpenMs() {
                // 0; pause unpackaged DjVu open probes in cancellation tests
                return integer(process.env.EVB_E2E_HOLD_DJVU_OPEN_MS, 0, 0, 60_000);
            },
            get issue124Acceptance() {
                // false; enable the selected-page print cancellation test hook
                return boolean(process.env.EVB_E2E_ISSUE_124_ACCEPTANCE);
            },
            get largePdfSaveOptimizeMinBytes() {
                // 64 MiB; let the save benchmark exercise optimization with its small fixture
                return integer(
                    process.env.EVB_LARGE_PDF_SAVE_OPTIMIZE_MIN_BYTES,
                    PDF_LOSSLESS_OPTIMIZE_MIN_BYTES,
                    1,
                    Number.MAX_SAFE_INTEGER,
                    false,
                );
            },
            get nativePdfImageCombineEnabled() {
                return boolean(process.env.EVB_PDF_IMAGE_COMBINE_ENABLE);
            },
            get nativePdfAssemblerEnabled() {
                return boolean(process.env.EVB_PDF_NATIVE_ASSEMBLER_ENABLE);
            },
            get nativeTiffCombineEnabled() {
                return boolean(process.env.EVB_TIFF_COMBINE_NATIVE_ENABLE);
            },
            get nativeToolAllowPackagedDiagnosticPaths() {
                // false; allow release verification to use a diagnostic native tool
                return boolean(process.env.EVB_NATIVE_TOOL_ALLOW_PACKAGED_DIAGNOSTIC_PATHS);
            },
            get hostCpus() {
                // unset; override detected logical CPUs in isolated automation runs
                const raw = process.env.EVB_TEST_HOST_CPUS;
                return raw === undefined || raw === '' ? undefined : integer(raw, 0, 1, 256) || undefined;
            },
            get hostRamMb() {
                // unset; override detected physical RAM (MiB) in isolated automation runs
                const raw = process.env.EVB_TEST_HOST_RAM_MB;
                return raw === undefined || raw === '' ? undefined : integer(raw, 0, 512, 1024 * 1024) || undefined;
            },
            get performanceMode() {
                return process.env.EVB_TEST_PERFORMANCE_MODE;
            },
            get printDialogMode() {
                // unset; replace the native print dialog in E2E
                return process.env.EVB_PRINT_DIALOG_TEST_MODE;
            },
            get printDialogOutputPath() {
                return process.env.EVB_PRINT_DIALOG_TEST_OUTPUT_PATH;
            },
            get scanCleanupEvidenceDirectory() {
                // unset; preserve scan cleanup evidence for release diagnostics
                return process.env.EVB_SCAN_CLEANUP_EVIDENCE_DIR?.trim();
            },
        };
    },
} as const;
