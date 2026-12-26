/** The subset of the standalone configuration tool used by the installed rehearsal. */
interface IRewrittenFile {
    readonly file: string;
    readonly before: string;
    readonly after: string;
    readonly replacements: readonly { readonly key: string }[];
}

interface IReplacement {
    readonly key: string;
    readonly production: string;
    readonly replacement: string;
}

export function predecessorReplacements(origin: string): readonly IReplacement[];

export function rewriteBundleText(text: string, replacements: readonly IReplacement[]): { readonly text: string };

/** The real update addresses that a bundle still contains. */
export function productionMarkersIn(text: string): string[];

export function rewriteDistElectron(options: { dist: string; origin: string }): { readonly files: readonly IRewrittenFile[] };

export function verifyPackagedAsar(options: {
    asar: string;
    delta: { readonly files: readonly Pick<IRewrittenFile, 'file' | 'after'>[] };
}): Promise<{ asar: string; checkedFiles: number; problems: string[] }>;
