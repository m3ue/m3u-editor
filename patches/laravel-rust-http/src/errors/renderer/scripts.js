import { createHighlighterCore } from 'shiki/core';
import { createJavaScriptRegexEngine } from 'shiki/engine/javascript';
import rust from 'shiki/langs/rust.mjs';
import light from 'shiki/themes/github-light.mjs';
import dark from 'shiki/themes/github-dark.mjs';

async function highlightSources() {
    const panels = document.querySelectorAll('.laravel-error .source-code[data-language="rust"]');
    if (!panels.length) return;

    const highlighter = await createHighlighterCore({
        langs: [rust],
        themes: [light, dark],
        engine: createJavaScriptRegexEngine(),
    });

    try {
        for (const panel of panels) {
            const lines = [...panel.querySelectorAll('.source-line')];
            const source = lines.map(line => [...line.childNodes]
                .filter(node => node !== line.firstElementChild)
                .map(node => node.textContent).join('')).join('\n');
            const { tokens } = highlighter.codeToTokens(source, {
                lang: 'rust',
                themes: { light: 'github-light', dark: 'github-dark' },
            });

            // Build every line before publishing; an error leaves the fallback intact...
            const fragments = tokens.map(tokens => {
                const fragment = document.createDocumentFragment();
                for (const token of tokens) {
                    const span = document.createElement('span');
                    span.textContent = token.content;
                    span.className = 'syntax-token';
                    for (const [property, value] of Object.entries(token.htmlStyle)) {
                        span.style.setProperty(property, value);
                    }
                    fragment.append(span);
                }
                return fragment;
            });
            lines.forEach((line, index) => line.replaceChildren(line.firstElementChild, fragments[index]));
        }
    } finally {
        highlighter.dispose();
    }
}

highlightSources().catch(() => {});
