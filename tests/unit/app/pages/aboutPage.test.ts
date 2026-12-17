// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h } from 'vue';
import AboutPage from '@app/pages/about.vue';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';

const mocks = vi.hoisted(() => ({
    desktopRuntime: false,
    openExternal: vi.fn(async () => undefined),
    translations: {
        'app.title': 'EVB Viewer',
        'about.eyebrow': 'Application',
        'about.title': 'About EVB Viewer',
        'about.version': 'Version {version}',
        'about.acknowledgementsHeading': 'Acknowledgements',
        'about.sentryAcknowledgement.message': 'Thank you to Sentry for supporting EVB Viewer through its open-source program.',
        'about.sentryAcknowledgement.linkLabel': 'Learn about Sentry for Open Source',
        'about.sentryAcknowledgement.privacyNotice':
            'The Sentry acknowledgement is bundled with EVB Viewer and does not contact Sentry. Error diagnostics are controlled separately in Privacy settings.',
        'about.legalHeading': 'Legal',
        'about.licenseLinkLabel': 'License',
        'about.thirdPartyNoticesLinkLabel': 'Third-party notices',
        'about.privacyPolicyLinkLabel': 'Privacy policy',
        'about.backToViewer': 'Back to viewer',
    } as Record<string, string>,
}));

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string, params?: Record<string, string>) => {
            const message = mocks.translations[key] ?? key;
            return Object.entries(params ?? {}).reduce((translated, [name, value]) => translated.replace(`{${name}}`, value), message);
        },
    }),
}));
vi.mock('@app/composables/useRuntimeEnvironment', () => ({
    useRuntimeEnvironment: () => ({
        isDesktopRuntime: {
            get value() {
                return mocks.desktopRuntime;
            },
        },
    }),
}));
const platformApi = createElectronPlatformApiFixture({ shell: { openExternal: mocks.openExternal } });
vi.mock('@app/utils/platform', () => ({ getPlatformAPI: () => platformApi }));

const NuxtLinkStub = defineComponent({
    props: {
        to: {
            type: String,
            required: true,
        },
    },
    setup:
        (props, { slots }) =>
        () =>
            h('a', { href: props.to }, slots.default?.()),
});
const IconStub = defineComponent({ setup: () => () => h('span', { 'aria-hidden': 'true' }) });
const activeUnmounts = new Set<() => void>();

function mountPage() {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(AboutPage);
    app.component('NuxtLink', NuxtLinkStub);
    app.component('AppIcon', IconStub);
    app.component(
        'AppBadge',
        defineComponent({
            setup:
                (_, { slots }) =>
                () =>
                    h('small', slots.default?.()),
        }),
    );
    app.mount(host);
    const unmount = () => {
        app.unmount();
        host.remove();
        activeUnmounts.delete(unmount);
    };
    activeUnmounts.add(unmount);
    return host;
}

const APP_VERSION = '1.2.3+0123456789ab';

beforeEach(() => {
    vi.stubGlobal('useHead', vi.fn());
    vi.stubGlobal('useRuntimeConfig', () => ({ public: { appVersion: APP_VERSION } }));
});

afterEach(() => {
    for (const unmount of [...activeUnmounts]) {
        unmount();
    }
    mocks.desktopRuntime = false;
    vi.clearAllMocks();
    vi.unstubAllGlobals();
});

describe('About and Acknowledgements page', () => {
    it('uses normal secure links in the hosted viewer and the shell capability in Electron', async () => {
        const hosted = mountPage();
        const hostedLink = hosted.querySelector<HTMLAnchorElement>('a[href="https://sentry.io/for/open-source/"]')!;
        const hostedClick = new MouseEvent('click', {
            bubbles: true,
            cancelable: true,
        });
        hostedLink.dispatchEvent(hostedClick);

        expect(hostedClick.defaultPrevented).toBe(false);
        expect(mocks.openExternal).not.toHaveBeenCalled();

        mocks.desktopRuntime = true;
        const desktop = mountPage();
        const desktopLink = desktop.querySelector<HTMLAnchorElement>('a[href="https://sentry.io/for/open-source/"]')!;
        const desktopClick = new MouseEvent('click', {
            bubbles: true,
            cancelable: true,
        });
        desktopLink.dispatchEvent(desktopClick);
        await Promise.resolve();

        expect(desktopClick.defaultPrevented).toBe(true);
        expect(mocks.openExternal).toHaveBeenCalledWith('https://sentry.io/for/open-source/');
    });

    it('labels the installed nightly build, independent of the user’s update preference', () => {
        vi.stubGlobal('useRuntimeConfig', () => ({ public: { appVersion: '1.2.3-nightly.20261215.3' } }));
        expect(mountPage().querySelector('.about-version small')?.textContent).toBe('updates.nightly');
    });

    it('displays Electron startupAppVersion over a mismatched runtimeConfig version', () => {
        Object.defineProperty(window, 'electronAPI', {
            configurable: true,
            value: createElectronPlatformApiFixture({ startupAppVersion: '0.1.586' }),
        });
        try {
            const host = mountPage();
            expect(host.querySelector('.about-version')?.textContent).toBe('Version 0.1.586');
        } finally {
            Reflect.deleteProperty(window, 'electronAPI');
        }
    });
});

it('#1608 explains a failed desktop external link', async () => {
    const messages: string[] = [];
    vi.stubGlobal('useToast', () => ({
        add: (notice: { title: string; description?: string }) => {
            messages.push([notice.title, notice.description].filter(Boolean).join(' '));
        },
    }));
    mocks.desktopRuntime = true;
    mocks.openExternal.mockRejectedValueOnce(new Error('No browser registered'));
    const host = mountPage();
    host.querySelector<HTMLAnchorElement>('a[target="_blank"]')!.dispatchEvent(
        new MouseEvent('click', { bubbles: true, cancelable: true }),
    );
    await Promise.resolve();
    await Promise.resolve();
    expect(messages.join(' ')).toMatch(/link|browser|external/i);
});

beforeEach(() => {
    vi.stubGlobal('useToast', () => ({ add: vi.fn() }));
});
