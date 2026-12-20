import type { App } from 'electron';
import { describe, expect, it, vi } from 'vitest';
import { bootDockIcon } from '@electron/bootstrap/runInitSequence';

const automation = vi.hoisted(() => ({ noFocus: false }));
vi.mock('@electron/config', () => ({ config: { isMac: true, automation } }));

function packagedLaunch() {
    const dock = { setIcon: vi.fn(), setBadge: vi.fn(), hide: vi.fn() };
    const app = { isPackaged: true, dock, hide: vi.fn() };
    const logger = { info: vi.fn(), warn: vi.fn(), debug: vi.fn(), error: vi.fn() };
    const appIconPath = '/Applications/EVB Viewer.app/Contents/Resources/icon.png';
    const launch = () => bootDockIcon({ app: app as unknown as App, appIconPath, devDockBadgeText: 'DEV', logger });
    return { appIconPath, dock, launch, logger };
}

describe('packaged Mac Dock artwork', () => {
    it('supplies the current bundle image on launch without a development badge', async () => {
        const { appIconPath, dock, launch } = packagedLaunch();
        await launch();
        expect(dock.setIcon).toHaveBeenCalledWith(appIconPath);
        expect(dock.setBadge).not.toHaveBeenCalled();
    });

    it('leaves the Dock hidden for automation', async () => {
        const { dock, launch } = packagedLaunch();
        automation.noFocus = true;
        try {
            await launch();
            expect(dock.hide).toHaveBeenCalled();
            expect(dock.setIcon).not.toHaveBeenCalled();
        } finally {
            automation.noFocus = false;
        }
    });

    it('keeps launching if the system refuses the icon', async () => {
        const { dock, launch, logger } = packagedLaunch();
        dock.setIcon.mockImplementation(() => {
            throw new Error('unavailable');
        });
        await launch();
        expect(logger.warn).toHaveBeenCalled();
    });
});
