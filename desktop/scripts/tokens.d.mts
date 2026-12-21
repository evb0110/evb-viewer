type TColor = [number, number, number, number];

export const CSS_PATH: string;
export const TOKENS_PATH: string;

export function readModes(css: string): { light: Map<string, string>; dark: Map<string, string> };

export function parseColor(value: string): TColor | null;

export function resolveTokens(
    css: string,
): { name: string; light: { kind: string; value: unknown }; dark: { kind: string; value: unknown } }[];

export function hex(color: TColor): string;

export function renderTokens(css: string): string;
