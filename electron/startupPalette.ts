// BrowserWindow, its placeholder document and the preload overlay paint
// before the stylesheet loads. Match --app-bg and --app-primary in main.css.
interface IStartupPalette {
    readonly background: string;
    readonly color: string;
    readonly spinnerTrack: string;
    readonly spinnerHead: string;
}

export const STARTUP_OVERLAY_PALETTES = {
    light: {
        background: '#fcfbf8',
        color: '#384f66',
        spinnerTrack: 'rgba(0, 0, 0, 0.12)',
        spinnerHead: '#384f66',
    },
    dark: {
        background: '#222321',
        color: '#b3cde4',
        spinnerTrack: 'rgba(255, 255, 255, 0.16)',
        spinnerHead: '#b3cde4',
    },
} as const satisfies Readonly<Record<'light' | 'dark', IStartupPalette>>;
