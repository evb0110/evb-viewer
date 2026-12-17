import { ICON_BUNDLE } from '#evb-icons';
import { createAppIcon } from './createAppIcon';

export { resolveBundledIconName } from './createAppIcon';

/**
 * Inline SVG icon from the build-time bundle. The icon paints with
 * `currentColor`, so it follows the text colour (forced colours included), and
 * custom icons keep their own `var(--app-…)` fills. Decorative by default.
 */
export default createAppIcon(ICON_BUNDLE);
