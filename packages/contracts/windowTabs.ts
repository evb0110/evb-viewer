import { createBrandedId, isBrandedString, parseBranded } from '@contracts/brand';
import type { TBrand } from '@contracts/brand';
import type { TDocumentInstanceId } from '@contracts/documentInstanceId';
import type { TDocumentRef } from '@contracts/documentRef';

export interface ITabMetadataCore {
    fileName: string | null;
    originalPath: TDocumentRef | null;
    originalBackend?: 'browser' | 'electron';
    documentInstanceId?: TDocumentInstanceId | null;
    isDirty: boolean;
    isDjvu: boolean;
}

export interface IEmptySplitPayload {
    kind: 'empty';
}

export interface IDjvuSplitPayload {
    kind: 'djvu';
    sourcePath: TDocumentRef;
    sourceBackend?: 'browser' | 'electron';
    currentPage?: number;
    totalPages?: number;
}

export interface IPdfSnapshotSplitPayload {
    kind: 'pdfSnapshot';
    fileName: string;
    originalPath: TDocumentRef | null;
    originalBackend?: 'browser' | 'electron';
    snapshotPath: TDocumentRef;
    snapshotBackend?: 'browser' | 'electron';
    isDirty: boolean;
    isGenerated?: boolean;
    currentPage?: number;
    totalPages?: number;
    viewState?: {
        zoom: number;
        zoomMode: 'custom' | 'fit-width' | 'fit-height';
        viewMode: 'single' | 'facing' | 'facing-first-single';
        viewRotation: 0 | 90 | 180 | 270;
        showSidebar: boolean;
        continuousScroll: boolean;
    };
}

export type TSplitPayload = IEmptySplitPayload | IDjvuSplitPayload | IPdfSnapshotSplitPayload;

export type TTabId = TBrand<string, 'TabId'>;

export function isTabId(value: unknown): value is TTabId {
    return isBrandedString<'TabId'>(value);
}

export function parseTabId(value: unknown): TTabId | null {
    const normalized = typeof value === 'string' ? value.trim() : value;
    return parseBranded(normalized, isTabId);
}

export function requireTabId(value: unknown): TTabId {
    const parsed = parseTabId(value);
    if (parsed === null) {
        throw new TypeError('Tab ID must be a non-empty string');
    }
    return parsed;
}

export function createTabId(prefix = 'tab'): TTabId {
    return createBrandedId(prefix, isTabId);
}
