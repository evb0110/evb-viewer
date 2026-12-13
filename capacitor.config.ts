import type { CapacitorConfig } from '@capacitor/cli';

export default {
    appId: 'com.evbviewer.app',
    appName: 'EVB Viewer',
    webDir: 'android/app/src/main/assets/public',
    server: {
        hostname: 'localhost',
        androidScheme: 'https',
        cleartext: false,
    },
    plugins: {
        SystemBars: {
            insetsHandling: 'native',
            initialViewportFitValueHint: 'cover',
        },
    },
    android: {
        allowMixedContent: false,
        zoomEnabled: false,
        resolveServiceWorkerRequests: false,
    },
} satisfies CapacitorConfig;
