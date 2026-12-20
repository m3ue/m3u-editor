import { useSyncExternalStore } from 'react';

/** The page a record sheet draws (`Action::slide_over()`), and the path it was opened over. */
export type OpenRecordSheet = {
    url: string;
    /** The page under the sheet: a visit anywhere else closes it. */
    over: string;
    /** Bumped on each open, so opening the same page again reloads it. */
    key: number;
};

let open: OpenRecordSheet | null = null;
let opened = 0;
const listeners = new Set<() => void>();

function emit(next: OpenRecordSheet | null) {
    open = next;
    listeners.forEach((listener) => listener());
}

function subscribe(listener: () => void) {
    listeners.add(listener);
    return () => listeners.delete(listener);
}

/** The open record sheet, if any. */
export function useRecordSheet(): OpenRecordSheet | null {
    return useSyncExternalStore(subscribe, () => open);
}

/** Draws a page of the app (a record's edit or view page) in a sheet over the current page. */
export function openRecordSheet(url: string) {
    emit({ url, over: window.location.pathname, key: ++opened });
}

export function closeRecordSheet() {
    emit(null);
}
