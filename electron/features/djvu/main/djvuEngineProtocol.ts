import type { IWasmLinearMemorySample } from '@contracts/wasmLinearMemory';
import type { IDjvuPageSize } from '@contracts/electronApiDjvu';
import type {
    IDjvuDocInfo,
    IDjvuOutlineRawItem,
    IDjvuPageInfo,
    IDjvuPageStructure,
    IDjvuPageTextRaw,
    TDjvuRenderMode,
} from '@djvu-core/djvuLibreTypes';
import type { IFileIdentity } from '@electron/utils/fileIdentity';

/** Plain wire startup descriptor sent from main to the DjVu utility host. */
export interface IDjvuEngineLaneWorkerData {
    engineDir: string;
}

/** Inner workerData supplied by the utility host to its DjVu worker thread. */
export interface IDjvuEngineWorkerData extends IDjvuEngineLaneWorkerData {
    wasmModule: WebAssembly.Module;
}

export type TDjvuNetpbmFormat = 'pbm' | 'pgm' | 'ppm';

export interface IDjvuEngineRenderToFileOptions {
    format: TDjvuNetpbmFormat;
    mode?: TDjvuRenderMode;
    subsample?: number;
    targetWidthPx?: number;
    targetHeightPx?: number;
}

export interface IDjvuEngineRenderToFileResult {
    width: number;
    height: number;
    present: boolean;
}

export interface IDjvuEngineDocInfoResult extends IDjvuDocInfo {
    sourceDpi: number;
}

export interface IDjvuEngineOutlineResult {
    raw: IDjvuOutlineRawItem[];
    pageComponents: Record<string, number>;
    pageCount: number;
}

export interface IDjvuEngineStagedResponse {
    readonly path: string;
    readonly bytes: number;
    readonly identity: IFileIdentity;
}

/** Maximum JSON payload size spilled to a main-owned DjVu response stage file. */
export const DJVU_ENGINE_MAX_RESPONSE_BYTES = 64 * 1024 * 1024;

/** Maximum serialized UTF-8 JSON size sent inline over utility IPC before spilling to stage. */
export const DJVU_ENGINE_INLINE_RESPONSE_MAX_BYTES = 16 * 1024;

export type TDjvuEngineWorkerRequest =
    | {
          id: number;
          type: 'getDocInfo';
          djvuPath: string;
      }
    | {
          id: number;
          type: 'getPageInfo';
          djvuPath: string;
          pageNumber: number;
      }
    | {
          id: number;
          type: 'getPageSizes';
          djvuPath: string;
          pageNumbers?: readonly number[];
      }
    | {
          id: number;
          type: 'getPageStructures';
          djvuPath: string;
          pageNumbers?: readonly number[];
      }
    | {
          id: number;
          type: 'getOutline';
          djvuPath: string;
      }
    | {
          id: number;
          type: 'getMetadata';
          djvuPath: string;
      }
    | {
          id: number;
          type: 'hasText';
          djvuPath: string;
      }
    | {
          id: number;
          type: 'getPageText';
          djvuPath: string;
          pageNumber: number;
          includeZones: boolean;
      }
    | {
          id: number;
          type: 'renderPageToFile';
          djvuPath: string;
          pageNumber: number;
          outputPath: string;
          options: IDjvuEngineRenderToFileOptions;
      };

/** Wire request sent from main to a hosted DjVu lane, optionally naming a response stage path. */
export type TDjvuEngineWireRequest =
    | (TDjvuEngineWorkerRequest & {
          responsePath?: string | undefined;
          responseMaxBytes?: number | undefined;
      })
    | {
          type: 'cancel';
          requestId?: number | undefined;
          reason?: string | undefined;
      };

export type TDjvuEngineWorkerReply =
    | {
          id: number;
          ok: true;
          heapBytes: number;
          /** The engine's linear memory over this request, sampled before any disposal. */
          memory?: IWasmLinearMemorySample;
          result?: unknown;
          stagedResult?: IDjvuEngineStagedResponse;
      }
    | {
          id: number;
          ok: false;
          errorCode?: 'wasm-integrity';
          heapBytes: number;
          memory?: IWasmLinearMemorySample;
          error: string;
          errorName?: string;
      };

export interface IDjvuEngineResultMap {
    getDocInfo: IDjvuEngineDocInfoResult;
    getPageInfo: IDjvuPageInfo;
    getPageSizes: IDjvuPageSize[];
    getPageStructures: IDjvuPageStructure[];
    getOutline: IDjvuEngineOutlineResult;
    getMetadata: Record<string, string>;
    hasText: boolean;
    getPageText: IDjvuPageTextRaw;
    renderPageToFile: IDjvuEngineRenderToFileResult;
}
