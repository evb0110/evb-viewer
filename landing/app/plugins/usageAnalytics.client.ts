export default defineNuxtPlugin(() => {
    if (!resolveLandingUsageConfig()) {
        return;
    }

    const router = useRouter();
    let initialSent = false;

    const sendInitial = () => {
        if (initialSent) {
            return;
        }
        initialSent = true;
        sendLandingUsage({ path: router.currentRoute.value.fullPath || window.location.pathname, referrer: document.referrer });
    };

    if (typeof onNuxtReady === 'function') {
        onNuxtReady(sendInitial);
    } else {
        sendInitial();
    }

    router.afterEach((to, from) => {
        if (!initialSent) {
            initialSent = true;
        } else if (to.path === from.path) {
            return;
        }
        sendLandingUsage({ path: to.fullPath || to.path });
    });
});
