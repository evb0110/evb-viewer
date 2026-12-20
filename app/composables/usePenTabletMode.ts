import type { TPenPressureResponse } from '@contracts/shared';

/**
 * Pen tablet mode and pen pressure, both app settings. In pen tablet mode
 * annotation tools stay on after each mark, the pen uses the active tool and
 * the mouse selects and moves annotations instead.
 */
export const usePenTabletMode = () => {
    const { settings, isLoaded, updateSetting } = useSettings();
    const enabled = computed(() => settings.value.penTabletMode === true);
    const pressure = computed<TPenPressureResponse>(() => settings.value.penPressure ?? 'normal');

    function setEnabled(value: boolean) {
        if (isLoaded.value && value !== enabled.value) {
            updateSetting('penTabletMode', value);
        }
    }

    function setPressure(value: TPenPressureResponse) {
        if (isLoaded.value && value !== pressure.value) {
            updateSetting('penPressure', value);
        }
    }

    return {
        enabled,
        pressure,
        setEnabled,
        setPressure,
        toggle: () => setEnabled(!enabled.value),
    };
};
