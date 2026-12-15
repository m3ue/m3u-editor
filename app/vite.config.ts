import inertia from '@inertiajs/vite';
import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';
import laravel from 'laravel-vite-plugin';
import { fileURLToPath } from 'node:url';
import { defineConfig, lazyPlugins } from 'vite-plus';

// The in-app player's live AC-3 conversion drives the coders the @mediabunny/* extensions register,
// so they register through a shim that records them (it imports the real Mediabunny itself)
const mediabunnyCoders = fileURLToPath(new URL('./resources/js/components/player/mediabunny/coders.ts', import.meta.url));
const mediabunnyCoderShim = {
    name: 'm3u-mediabunny-coders',
    enforce: 'pre' as const,
    resolveId(source: string, importer: string | undefined) {
        return source === 'mediabunny' && importer?.includes('/node_modules/@mediabunny/') ? mediabunnyCoders : null;
    },
};

export default defineConfig(({ isSsrBuild }) => ({
    // The editor's .env is one level up, beside lang/ and public/ (the Laravel plugin reads APP_URL from it)
    envDir: '..',
    lint: {
        ignorePatterns: ['public/**', 'bootstrap/ssr/**', 'storage/**', 'target/**'],
        options: { denyWarnings: true, typeAware: true, typeCheck: true },
    },
    fmt: {
        printWidth: 120,
        tabWidth: 4,
        singleQuote: true,
        ignorePatterns: ['**/*.md', 'resources/views/**'],
    },
    plugins: lazyPlugins(() => [
        laravel({
            input: 'resources/js/app.tsx',
            refresh: ['resources/views/**'],
            detectTls: false,
        }),
        // No server-side rendering: the worker renders the root view itself
        inertia({ ssr: false }),
        react(),
        tailwindcss(),
        mediabunnyCoderShim,
    ]),
    // Pre-bundling skips plugins, so the extensions would miss the coder shim in development
    optimizeDeps: { exclude: ['@mediabunny/ac3', '@mediabunny/aac-encoder', '@mediabunny/dts', '@mediabunny/truehd'] },
    ssr: isSsrBuild ? { noExternal: true } : undefined,
    server: {
        host: 'localhost',
        watch: { ignored: ['**/storage/**', '**/target/**', '**/parity/**'] },
    },
}));
