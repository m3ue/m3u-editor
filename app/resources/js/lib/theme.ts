export type Theme = 'light' | 'dark' | 'system';

export function currentTheme(): Theme {
    return (localStorage.getItem('theme') as Theme | null) ?? 'system';
}

/** Saves the choice and applies it, as the root view's script does before the first paint. */
export function applyTheme(theme: Theme): void {
    localStorage.setItem('theme', theme);
    const dark = theme === 'dark' || (theme === 'system' && matchMedia('(prefers-color-scheme: dark)').matches);
    document.documentElement.classList.toggle('dark', dark);
}
