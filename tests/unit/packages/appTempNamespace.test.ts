import { describe, expect, it } from 'vitest';
import { getAppStateDir } from '@node-runtime/appTempNamespace';

describe('Windows application state directory', () => {
    const home = 'C:\\Users\\Ada';

    it('uses the trimmed LOCALAPPDATA directory with Windows separators', () => {
        expect(getAppStateDir({ LOCALAPPDATA: ' D:/Local State ' }, 'win32', home)).toBe('D:\\Local State\\evb-viewer-state');
    });

    it.each([undefined, '  '])('falls back to AppData\\Local for LOCALAPPDATA %j', (LOCALAPPDATA) => {
        expect(getAppStateDir({ LOCALAPPDATA }, 'win32', home)).toBe('C:\\Users\\Ada\\AppData\\Local\\evb-viewer-state');
    });
});
