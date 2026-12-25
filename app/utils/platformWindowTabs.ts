import type { IWindowTabsCapability } from '@contracts/windowTabsPlatformFeature';
import { getPlatformAPI } from '@app/utils/platform';

export function getWindowTabsCapability(): IWindowTabsCapability {
    return getPlatformAPI().windowTabs;
}
