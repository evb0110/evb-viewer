export type TStartSection = 'recent' | 'combine' | 'settings';

export type TSettingsDisclosure = 'keyboardShortcuts';

export interface ISettingsPresentation {
    /** One-shot destination. Ordinary scroll snapshots never retain a menu jump. */
    focusUpdates?: boolean;
    scrollTop: number;
    openDisclosures: TSettingsDisclosure[];
}

export interface IStartPresentation {
    section: TStartSection;
    settings?: ISettingsPresentation;
}
