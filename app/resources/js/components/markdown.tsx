import { Fragment, type ReactNode } from 'react';

/**
 * A small Markdown renderer for release notes and the Copilot's answers: headings, lists, tables,
 * quotes, rules, paragraphs, fenced code, and inline code, bold, italics and links. It builds React elements only, so no HTML in the
 * source reaches the page (as `Str::markdown(['html_input' => 'escape'])` escaped it).
 */
export function Markdown({ source, className }: { source: string; className?: string }) {
    return <div className={className}>{blocks(source.replace(/\r\n?/g, '\n'))}</div>;
}

function blocks(source: string): ReactNode[] {
    const lines = source.split('\n');
    const out: ReactNode[] = [];
    let index = 0;
    while (index < lines.length) {
        const line = lines[index];
        if (line.trim() === '') {
            index++;
            continue;
        }
        if (line.trimStart().startsWith('```')) {
            const code: string[] = [];
            index++;
            while (index < lines.length && !lines[index].trimStart().startsWith('```')) {
                code.push(lines[index++]);
            }
            index++;
            out.push(
                <pre key={out.length} className="my-2 overflow-x-auto rounded-md bg-muted p-3 text-xs">
                    <code>{code.join('\n')}</code>
                </pre>,
            );
            continue;
        }
        const heading = /^(#{1,6})\s+(.*)$/.exec(line);
        if (heading) {
            const sizes = ['text-xl', 'text-lg', 'text-base', 'text-sm', 'text-sm', 'text-sm'];
            out.push(
                <p key={out.length} className={`mt-4 mb-2 font-semibold first:mt-0 ${sizes[heading[1].length - 1]}`}>
                    {inline(heading[2])}
                </p>,
            );
            index++;
            continue;
        }
        if (/^\s*(-{3,}|\*{3,}|_{3,})\s*$/.test(line)) {
            out.push(<hr key={out.length} className="my-4 border-border" />);
            index++;
            continue;
        }
        if (line.trimStart().startsWith('|') && index + 1 < lines.length && /^\s*\|?[\s:|-]+\|[\s:|-]*$/.test(lines[index + 1])) {
            const header = cells(line);
            const rows: string[][] = [];
            index += 2;
            while (index < lines.length && lines[index].trimStart().startsWith('|')) {
                rows.push(cells(lines[index++]));
            }
            out.push(
                <div key={out.length} className="my-2 overflow-x-auto rounded-md border">
                    <table className="w-full text-left text-xs">
                        <thead className="bg-muted/60">
                            <tr>
                                {header.map((cell, key) => (
                                    <th key={key} className="px-2 py-1.5 font-medium">
                                        {inline(cell)}
                                    </th>
                                ))}
                            </tr>
                        </thead>
                        <tbody>
                            {rows.map((row, at) => (
                                <tr key={at} className="border-t">
                                    {row.map((cell, key) => (
                                        <td key={key} className="px-2 py-1.5 align-top">
                                            {inline(cell)}
                                        </td>
                                    ))}
                                </tr>
                            ))}
                        </tbody>
                    </table>
                </div>,
            );
            continue;
        }
        if (line.trimStart().startsWith('>')) {
            const quoted: string[] = [];
            while (index < lines.length && lines[index].trimStart().startsWith('>')) {
                quoted.push(lines[index++].trimStart().replace(/^>\s?/, ''));
            }
            out.push(
                <blockquote key={out.length} className="my-2 border-l-2 pl-3 text-muted-foreground">
                    {blocks(quoted.join('\n'))}
                </blockquote>,
            );
            continue;
        }
        if (/^\s*([-*+]|\d+\.)\s+/.test(line)) {
            const ordered = /^\s*\d+\./.test(line);
            const items: string[] = [];
            while (index < lines.length && /^\s*([-*+]|\d+\.)\s+/.test(lines[index])) {
                items.push(lines[index].replace(/^\s*([-*+]|\d+\.)\s+/, ''));
                index++;
            }
            const List = ordered ? 'ol' : 'ul';
            out.push(
                <List key={out.length} className={`my-2 space-y-1 pl-5 ${ordered ? 'list-decimal' : 'list-disc'}`}>
                    {items.map((item, key) => (
                        <li key={key}>{inline(item)}</li>
                    ))}
                </List>,
            );
            continue;
        }
        const paragraph: string[] = [];
        while (
            index < lines.length &&
            lines[index].trim() !== '' &&
            !/^(#{1,6})\s+/.test(lines[index]) &&
            !/^\s*([-*+]|\d+\.)\s+/.test(lines[index]) &&
            !/^\s*(-{3,}|\*{3,}|_{3,})\s*$/.test(lines[index]) &&
            !lines[index].trimStart().startsWith('|') &&
            !lines[index].trimStart().startsWith('>') &&
            !lines[index].trimStart().startsWith('```')
        ) {
            paragraph.push(lines[index++]);
        }
        out.push(
            <p key={out.length} className="my-2">
                {inline(paragraph.join(' '))}
            </p>,
        );
    }
    return out;
}

/** A table row's cells, without its outer pipes. */
function cells(line: string): string[] {
    return line
        .trim()
        .replace(/^\|/, '')
        .replace(/\|$/, '')
        .split('|')
        .map((cell) => cell.trim());
}

/** Inline code, links, bold and italics, and bare URLs. */
function inline(text: string): ReactNode[] {
    const pattern = /(`[^`]+`)|\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)|\*\*([^*]+)\*\*|__([^_]+)__|\*([^*]+)\*|(https?:\/\/[^\s)]+)/g;
    const out: ReactNode[] = [];
    let last = 0;
    for (const match of text.matchAll(pattern)) {
        const at = match.index ?? 0;
        if (at > last) {
            out.push(text.slice(last, at));
        }
        const key = out.length;
        if (match[1]) {
            out.push(
                <code key={key} className="rounded bg-muted px-1 py-0.5 text-xs">
                    {match[1].slice(1, -1)}
                </code>,
            );
        } else if (match[2] && match[3]) {
            out.push(link(key, match[3], inline(match[2])));
        } else if (match[4] || match[5]) {
            out.push(<strong key={key}>{inline(match[4] ?? match[5])}</strong>);
        } else if (match[6]) {
            out.push(<em key={key}>{inline(match[6])}</em>);
        } else if (match[7]) {
            out.push(link(key, match[7], match[7]));
        }
        last = at + match[0].length;
    }
    if (last < text.length) {
        out.push(text.slice(last));
    }
    return out.map((node, key) => (typeof node === 'string' ? <Fragment key={`t${key}`}>{node}</Fragment> : node));
}

function link(key: number, href: string, children: ReactNode) {
    return (
        <a key={key} href={href} target="_blank" rel="noopener noreferrer" className="text-primary underline-offset-4 hover:underline">
            {children}
        </a>
    );
}
