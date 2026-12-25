// The polkit action behind the app's own update. It names one program with
// one argument, so the password dialog says what is about to happen. The
// helper checks everything else itself (desktop/updater/src/linux.rs).
import { registerHooks } from 'node:module';

const packages = new URL('../../../packages/', import.meta.url);
registerHooks({
    resolve(specifier, context, nextResolve) {
        const match = /^@(i18n-core|i18n-app|contracts)(?:\/([a-zA-Z0-9/]+))?$/u.exec(specifier);
        return nextResolve(match ? new URL(`${match[1]}/${match[2] ?? 'index'}.ts`, packages).href : specifier, context);
    },
});
const { LOCALE_MESSAGES } = await import('../../../packages/i18n-app/locales.ts');

const escape = (text) => text.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;');

/** @param {{ appId: string, productName: string, helper: string }} plan */
export function polkitPolicy({ appId, productName, helper }) {
    const action = appId + '.update';
    const program = `/opt/${productName}/${helper}`;
    const messages = Object.entries(LOCALE_MESSAGES).map(([locale, { updates }]) => {
        const language = locale === 'en' ? '' : ` xml:lang="${locale.replace('-', '_')}"`;
        return `    <message${language}>${escape(updates.installPasswordReason.replace('{name}', productName))}</message>`;
    });
    const text = `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE policyconfig PUBLIC
 "-//freedesktop//DTD PolicyKit Policy Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/PolicyKit/1/policyconfig.dtd">
<policyconfig>
  <vendor>EVB Viewer</vendor>
  <vendor_url>https://github.com/evb0110/evb-viewer</vendor_url>
  <action id="${action}">
${messages.join('\n')}
    <defaults>
      <allow_any>auth_admin</allow_any>
      <allow_inactive>auth_admin</allow_inactive>
      <allow_active>auth_admin</allow_active>
    </defaults>
    <annotate key="org.freedesktop.policykit.exec.path">${escape(program)}</annotate>
    <annotate key="org.freedesktop.policykit.exec.argv1">--install</annotate>
  </action>
</policyconfig>
`;
    return { action, helper: program, path: `/usr/share/polkit-1/actions/${action}.policy`, text };
}
