import { readFile } from 'node:fs/promises';
import { build } from 'esbuild';

await build({
    entryPoints: ['scripts.js'],
    bundle: true,
    format: 'iife',
    target: 'es2022',
    minify: true,
    supported: { 'template-literal': false },
    legalComments: 'inline',
    banner: { js: `/*!\n${await readFile('HIGHLIGHT-LICENSES.txt', 'utf8')}\n*/` },
    outfile: 'dist/scripts.js',
});
