const film = document.querySelector('#film');
const chapters = [...document.querySelectorAll('.screening a[href^="?t="]')];
const startTime = url => Number(new URL(url).searchParams.get('t'));
const times = chapters.map(link => startTime(link.href));

function highlight() {
    const current = times.findLastIndex(time => time <= film.currentTime);
    chapters.forEach((link, index) => {
        if (index === current) link.setAttribute('aria-current', 'time');
        else link.removeAttribute('aria-current');
    });
}

const start = startTime(location.href);
if (start > 0 && times.includes(start)) {
    film.currentTime = start;
    film.preload = 'metadata';
}
highlight();
film.addEventListener('timeupdate', highlight);

chapters.forEach((link, index) => {
    link.addEventListener('click', event => {
        if (event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return;
        event.preventDefault();
        film.currentTime = times[index];
        history.replaceState(null, '', link.href);
        highlight();
        if (film.getBoundingClientRect().top < 0) film.scrollIntoView({block: 'nearest'});
        film.play().catch(() => film.focus());
    });
});
