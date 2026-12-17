// Plugins evaluate in file order, so this installs the Firefox 115 ESR
// fallbacks before any other plugin module or page code runs.
import '@app/platform/legacyBrowserBuiltins';

export default defineNuxtPlugin({ name: 'legacy-browser-builtins' });
