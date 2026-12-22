// Use the candidate's catalog order and titles, including region variants.
import { readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { gunzipSync } from 'node:zlib';

const directory = process.argv[2];
const { LOCALE_DEFINITIONS } = await import(pathToFileURL(resolve('packages/i18n-core/localeDefinitions.ts')).href);
const menus = LOCALE_DEFINITIONS.map(({ code, name }) => {
    const text = JSON.parse(gunzipSync(readFileSync(resolve(directory, `${code}.json.gz`))).toString());
    return {
        code,
        language: `${text['settings.language']} ${name}`,
        languageLabel: text['settings.language'],
        languageName: name,
        file: text['menu.file'],
        edit: text['menu.edit'],
        selectAll: text['menu.selectAll'],
        pages: text['menu.pages'],
        annotate: text['mobile.annotate'],
        scanAndOcr: text['toolbar.scanAndOcr'],
        numberPages: text['pageNumbering.numberPages'],
        prefix: text['pageNumbering.prefix'],
        applicationMenu: text['toolbar.appMenu'],
        view: text['menu.view'],
        window: text['menu.window'],
        recent: text['menu.openRecent'],
        close: text['menu.closeTab'],
        settings: text['toolbar.settings'],
    };
});
writeFileSync(resolve(directory, 'menus.json'), JSON.stringify(menus), { flag: 'wx' });
