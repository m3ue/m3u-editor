/** The CSRF token the framework sets in the `XSRF-TOKEN` cookie, for a request made with `fetch`. */
export function xsrfToken(): string {
    const cookie = document.cookie.split('; ').find((item) => item.startsWith('XSRF-TOKEN='));
    return cookie ? decodeURIComponent(cookie.slice('XSRF-TOKEN='.length)) : '';
}

/** A JSON request to one of the app's routes, with the CSRF token and the session's cookies. */
export function fetchJson(url: string, init: RequestInit = {}): Promise<Response> {
    return fetch(url, {
        ...init,
        credentials: 'same-origin',
        headers: {
            Accept: 'application/json',
            'Content-Type': 'application/json',
            'X-Requested-With': 'XMLHttpRequest',
            'X-XSRF-TOKEN': xsrfToken(),
            ...init.headers,
        },
    });
}
