/**
 * The named qpdf commands as data. Ports outside `@pdf-core` (Scan Cleanup)
 * carry these; `@pdf-core/qpdfCommands` derives each shell's argv from them.
 */

export interface IQpdfInput {
    inputPath: string;
}

export interface IQpdfRewritePaths extends IQpdfInput {
    outputPath: string;
}

export type TQpdfInspect =
    | { kind: 'version' }
    | (IQpdfInput & { kind: 'pages' })
    | (IQpdfInput & { kind: 'json'; key?: 'outlines' | 'qpdf' })
    | (IQpdfInput & { kind: 'object'; objectNumber: string; generation?: string; stream?: 'raw' | 'filtered' });

/** A `--pages` source: `.` (the primary input) or another file, with an optional range (all pages when omitted). */
export type TQpdfPageSelection = { source: 'primary'; range: string } | (IQpdfInput & { source: 'file'; range?: string });

export interface IQpdfRotation {
    degrees: 0 | 90 | 180 | 270;
    range: string;
}

/**
 * The named qpdf commands EVB Viewer runs. Callers name a command and its host
 * paths; each shell maps those paths onto its own sandbox and derives argv
 * through `buildQpdfCommandArgs`, so a host path never reaches qpdf as a flag,
 * page range or null device.
 */
export type TQpdfCommand =
    | (IQpdfInput & { command: 'check' | 'page-count' | 'discard' })
    | { command: 'inspect'; inspect: TQpdfInspect }
    | (IQpdfRewritePaths & { command: 'rewrite' | 'lossless-rewrite' | 'conformance-repair' })
    | (IQpdfRewritePaths & { command: 'optimize-rewrite'; optimize: { compressStreams: boolean; linearize: boolean } })
    | (IQpdfRewritePaths & { command: 'page-subset'; range: string })
    | {
          command: 'assemble-pages';
          primaryInputPath?: string;
          pages: readonly TQpdfPageSelection[];
          coalesceContents?: true;
          outputPath: string;
      }
    | (IQpdfRewritePaths & { command: 'rotate'; rotations: readonly IQpdfRotation[] })
    | (IQpdfRewritePaths & { command: 'qdf' })
    | (IQpdfRewritePaths & { command: 'default-rewrite'; warningExitZero?: true })
    | (IQpdfRewritePaths & {
          command: 'fixture-encrypt';
          userPassword: string;
          ownerPassword: string;
          revision: 2 | 3 | 4 | 5 | 6;
          preserveStreamData?: true;
          disableObjectStreams?: true;
      });
