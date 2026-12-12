export type TExternalPdfOracleTool = 'pdftotext' | 'pdftoppm' | 'pdfimages' | 'pdfinfo';

export const EXTERNAL_PDF_ORACLE_ENV_VARS: Readonly<Record<TExternalPdfOracleTool, string>>;

export interface IFindExternalExecutableOptions {
    env?: NodeJS.ProcessEnv | undefined;
    platform?: NodeJS.Platform | undefined;
}

export interface IResolveExternalPdfOracleOptions {
    env?: NodeJS.ProcessEnv | undefined;
    override?: string | undefined;
    platform?: NodeJS.Platform | undefined;
    required?: boolean | undefined;
}

export interface ICreateProductEnvWithoutPopplerOracleOptions {
    platform?: NodeJS.Platform | undefined;
    shadowDirRoot?: string | undefined;
    extraBlockedTools?: readonly string[] | undefined;
}

export function isExternalPdfOracleTool(tool: string): tool is TExternalPdfOracleTool;
export function isBundledPopplerResourcePath(candidatePath: string): boolean;
export function findExternalExecutableOnPath(tool: string, options?: IFindExternalExecutableOptions): string | null;
export function resolveExternalPdfOracle(
    tool: TExternalPdfOracleTool,
    options?: Omit<IResolveExternalPdfOracleOptions, 'required'> & { required?: true | undefined },
): string;
export function resolveExternalPdfOracle(
    tool: TExternalPdfOracleTool,
    options: Omit<IResolveExternalPdfOracleOptions, 'required'> & { required: false },
): string | null;
export function resolveExternalPdfOracle(tool: TExternalPdfOracleTool, options?: IResolveExternalPdfOracleOptions): string | null;
export function createProductEnvWithoutPopplerOracle(
    env?: NodeJS.ProcessEnv,
    options?: ICreateProductEnvWithoutPopplerOracleOptions,
): NodeJS.ProcessEnv;
