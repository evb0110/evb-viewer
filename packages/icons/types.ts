/** One icon as the client bundle ships it: the inner SVG markup and its frame. */
export interface IBundledIcon {
    readonly body: string;
    readonly viewBox: string;
    /** Root `<svg>` paint attributes a custom icon declares (`fill="none"`). */
    readonly attributes: Readonly<Record<string, string>>;
}
