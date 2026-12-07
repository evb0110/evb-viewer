export type TStartSection = 'recent' | 'combine' | 'settings';

export type TSettingsDisclosure = 'keyboardShortcuts';

export interface ISettingsPresentation {
    scrollTop: number;
    openDisclosures: TSettingsDisclosure[];
}

export interface IStartPresentation {
    section: TStartSection;
    settings?: ISettingsPresentation;
}
