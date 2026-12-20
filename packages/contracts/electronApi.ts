import type { IPlatformApi } from '@contracts/platformApi';
import type { IUpdatesCapability } from '@contracts/updatesPlatformFeature';
import type { IDiagnosticsRendererCapability } from '@contracts/diagnostics/diagnosticsPreference';
import type { IHostEnvironmentSnapshot } from '@contracts/hostPlatformFeature';
import type { TUiScalePreference } from '@contracts/shared';

export type * from '@contracts/agent';
export type * from '@contracts/pdfConformance';
export type * from '@contracts/documentRevision';
export type * from '@contracts/electronApiCommon';
export type * from '@contracts/electronApiDocuments';
export type * from '@contracts/electronApiOcr';
export type * from '@contracts/ocrPlatformFeature';
export type * from '@contracts/agentPlatformFeature';
export type * from '@contracts/scan-cleanup/electronApiScanCleanup';
export type * from '@contracts/updatesPlatformFeature';
export type * from '@contracts/windowTabsPlatformFeature';
export type * from '@contracts/electronApiDjvu';
export type * from '@contracts/djvuPlatformFeature';
export type * from '@contracts/electronApiPageOps';
export type * from '@contracts/hostPlatformFeature';
export * from '@contracts/hostResourceProfile';
export type * from '@contracts/imageExportPlatformFeature';
export type * from '@contracts/pageOpsPlatformFeature';
export type * from '@contracts/searchPlatformFeature';
export type * from '@contracts/settingsPlatformFeature';
export type * from '@contracts/shellPlatformFeature';

export interface IElectronAPI extends IPlatformApi {
    diagnostics: IDiagnosticsRendererCapability;
    /** The display application version Electron main passed to this window at creation. */
    startupAppVersion: string | null;
    readonly integratedTitleBar: boolean;
    /** The host main passed to this window at creation, readable before the first layout. */
    startupHostEnvironment: Readonly<IHostEnvironmentSnapshot> | null;
    /** The stored UI scale preference at window creation, readable before settings load. */
    startupUiScalePreference: TUiScalePreference | null;
    updates: IUpdatesCapability;
}
