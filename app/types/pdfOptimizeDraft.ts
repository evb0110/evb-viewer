import type { IPdfOptimizeDraftSample, IPdfOptimizeSettings } from '@contracts/electronApiDocuments';

export type TPdfOptimizeDraftOptions = Pick<IPdfOptimizeSettings, 'jpegQuality' | 'colorMode' | 'maxDpi' | 'imageScale'>;

export interface IPdfOptimizeDraft {
    pageNumber: number;
    status: 'loading' | 'unavailable' | 'ready';
    frame: { sample: IPdfOptimizeDraftSample; jpeg: Uint8Array } | null;
}
