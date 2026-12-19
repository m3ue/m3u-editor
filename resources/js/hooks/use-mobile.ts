import * as React from 'react';

const MOBILE_BREAKPOINT = 768;

/** The width the sidebar may open at, the theme's `nav` breakpoint (`--breakpoint-nav`, 73.125rem). */
export const SIDEBAR_EXPANDS_AT = 1170;

/** Whether the window is at least `width` pixels wide, kept current as it resizes. */
export function useMinWidth(width: number) {
    const query = `(min-width: ${width}px)`;
    // Read now rather than after the first render, so a wide window never flashes the narrow layout
    const [matches, setMatches] = React.useState(() => typeof window !== 'undefined' && window.matchMedia(query).matches);

    React.useEffect(() => {
        const mql = window.matchMedia(query);
        const onChange = () => setMatches(mql.matches);
        mql.addEventListener('change', onChange);
        onChange();
        return () => mql.removeEventListener('change', onChange);
    }, [query]);

    return matches;
}

export function useIsMobile() {
    const [isMobile, setIsMobile] = React.useState<boolean | undefined>(undefined);

    React.useEffect(() => {
        const mql = window.matchMedia(`(max-width: ${MOBILE_BREAKPOINT - 1}px)`);
        const onChange = () => {
            setIsMobile(window.innerWidth < MOBILE_BREAKPOINT);
        };
        mql.addEventListener('change', onChange);
        setIsMobile(window.innerWidth < MOBILE_BREAKPOINT);
        return () => mql.removeEventListener('change', onChange);
    }, []);

    return !!isMobile;
}
