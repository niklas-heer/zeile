// Only the homepage loads this file. Keep the report viewer and plugin source private.
(() => {
    if (location.origin !== 'https://zeile.nheer.io' || navigator.webdriver ||
        navigator.doNotTrack === '1' || navigator.globalPrivacyControl) return;

    const sent = new Set();
    function count(event) {
        if (sent.has(event)) return;
        sent.add(event);
        fetch('/_events/' + event, {
            method: 'POST',
            headers: {'X-Site-Event': '1'},
            credentials: 'omit',
            referrerPolicy: 'no-referrer',
            keepalive: true,
            redirect: 'error',
        }).catch(() => {});
    }
    function visible() {
        if (document.visibilityState !== 'visible') return;
        count('view');
        document.removeEventListener('visibilitychange', visible);
    }
    document.addEventListener('visibilitychange', visible);
    visible();

    const controls = document.querySelector('#studio .studio-bar');
    controls.addEventListener('input', () => count('engage'));
    controls.addEventListener('click', e => {
        if (e.target.closest('button')) count('engage');
    });
    document.getElementById('mr-download').addEventListener('click', () => count('save-plugin'));
    document.addEventListener('click', e => {
        const link = e.target.closest('a');
        if (!link) return;
        if (link.matches('[href^="/docs/"]')) count('docs');
        else if (link.matches('[href^="/watch/"]')) count('video');
        else if (link.matches('.download-actions .btn')) count('download');
        else if (link.matches('.github')) count('github');
    });
})();
