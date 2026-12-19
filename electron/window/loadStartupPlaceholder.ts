import { STARTUP_OVERLAY_PALETTES } from '@electron/startupPalette';
import type { BrowserWindow } from 'electron';
import { escape } from 'es-toolkit/string';
import type { ILogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';

interface IStartupAppearance {
    theme?: 'light' | 'dark' | 'system';
    uiScale?: number;
}

export function buildStartupPlaceholderHtml(title: string, { theme, uiScale = 1 }: IStartupAppearance = {}) {
    const colorScheme = theme === 'light' || theme === 'dark' ? theme : 'light dark';
    const palette = STARTUP_OVERLAY_PALETTES[theme === 'dark' ? 'dark' : 'light'];
    const scale = Number.isFinite(uiScale) ? Math.max(0.85, Math.min(uiScale, 1.25)) : 1;

    return `<!doctype html>
<html>
<head>
<meta charset="utf-8">
<title>${escape(title)}</title>
<style>
html {
  color-scheme: ${colorScheme};
  font-size: ${16 * scale}px;
}
html,
body {
  width: 100%;
  height: 100%;
  margin: 0;
  background: ${palette.background};
  color: ${palette.color};
  font-family: system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  line-height: 1;
}
${
    colorScheme === 'light dark'
        ? `@media (prefers-color-scheme: dark) {
  html,
  body {
    background: ${STARTUP_OVERLAY_PALETTES.dark.background};
    color: ${STARTUP_OVERLAY_PALETTES.dark.color};
  }
}
`
        : ''
}body {
  display: flex;
  align-items: center;
  justify-content: center;
}
.loader {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 0.625rem;
  font-size: 0.8125rem;
}
.spinner {
  box-sizing: border-box;
  width: 1.25rem;
  height: 1.25rem;
  border-radius: 999px;
  border: 0.1875rem solid color-mix(in srgb, currentColor 25%, transparent);
  border-top-color: currentColor;
  animation: spin 1s linear infinite;
}
@keyframes spin {
  to { transform: rotate(360deg); }
}
@media (prefers-reduced-motion: reduce) {
  .spinner { animation: none; }
}
</style>
</head>
<body>
<main class="loader" role="status" aria-live="polite">
  <div class="spinner" aria-hidden="true"></div>
  <div>Loading…</div>
</main>
</body>
</html>`;
}

export async function loadStartupPlaceholder(
    window: BrowserWindow,
    options: IStartupAppearance & {
        title: string;
        logger: Pick<ILogger, 'warn'>;
    },
) {
    try {
        await window.loadURL('about:blank');
        if (window.isDestroyed()) {
            return;
        }

        await window.webContents.executeJavaScript(`
            document.open();
            document.write(${JSON.stringify(buildStartupPlaceholderHtml(options.title, options))});
            document.close();
        `);
    } catch (error) {
        options.logger.warn('Failed to load startup placeholder', { errorMessage: getErrorMessage(error) });
    }
}
