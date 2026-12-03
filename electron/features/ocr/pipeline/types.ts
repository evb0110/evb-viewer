import type {IOcrErrorEnvelope, IOcrDiagnostic, TOcrSearchablePdfPages, TOcrCompletionOutcome} from '@contracts/electronApiOcr';
import type {TDocumentRevisionToken} from '@contracts/documentRevision';
import type {TPdfOcrNormalizedBox} from '@contracts/pdfOcrTextVisibility';

export interface IOcrPipelinePaths {
    tessdataPath: string;
    pdftoppmBinary: string;
    pdfinfoBinary?: string;
    pdftotextBinary?: string;
    pdfimagesBinary?: string;
    popplerDataDir?: string;
    popplerFontConfigDir?: string;
    pdfPageOpsBinary?: string;
    scanCleanupBinary?: string;
    tempDir: string;
}

type TOcrLogLevel = 'debug' | 'warn' | 'error';

export type TWorkerLog = (level: TOcrLogLevel, message: string, data?: Record<string, unknown>) => void;

export interface IOcrPdfPageRequest {
    pageNumber: number;
    languages: string[];
    paintedTextBoxes?: readonly TPdfOcrNormalizedBox[];
}

export type TOcrPdfPageSelection = TOcrSearchablePdfPages;

export type TOcrJobResult =
    | {
          success: true;
          pdfPath: string;
          sourceDocumentRevisionToken: TDocumentRevisionToken;
          resultSha256: string;
          requiresCleanupAck: boolean;
          errors: string[];
          diagnostics?: IOcrDiagnostic[];
          /** Errors and diagnostics dropped past the job's collector bound. */
          omittedCount?: number;
      }
    | {
          success: false;
          errors: string[];
          outcome?: TOcrCompletionOutcome;
          diagnostics?: IOcrDiagnostic[];
          omittedCount?: number;
          errorEnvelope?: IOcrErrorEnvelope;
      };
