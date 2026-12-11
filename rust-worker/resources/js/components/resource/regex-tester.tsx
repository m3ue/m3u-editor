import { Download, FlaskConical, Play } from 'lucide-react';
import { useState } from 'react';

import { samples as samplesRoute, test as testRoute } from '@/actions/app/http/handlers/ui/resource/regex_tester';
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Field, FieldDescription, FieldGroup, FieldLabel } from '@/components/ui/field';
import { Input } from '@/components/ui/input';
import { InputGroupButton } from '@/components/ui/input-group';
import { Sheet, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { Textarea } from '@/components/ui/textarea';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { __ } from '@/lib/i18n';
import { type RegexTester } from '@/wayfinder/pages';

/** What `/regex-tester` found: the pattern's error, else each sample's outcome. */
type Tested = { error: string | null; results: { input: string; matches: boolean; output: string }[] };

async function getJson<T>(url: string): Promise<T> {
    const response = await fetch(url, { headers: { Accept: 'application/json' }, credentials: 'same-origin' });
    return (await response.json()) as T;
}

/**
 * The regex tester (`RegexTesterAction`): a "Test" button that opens a panel to try a pattern
 * (and replacement) on sample values, typed or loaded from the user's own, and, for a pattern
 * field, apply them back to the form.
 */
export function RegexTesterPanel({
    tester,
    pattern: initialPattern,
    context,
    inline,
    onApply,
}: {
    tester: RegexTester;
    /** The field's pattern, which a tester that applies starts from. */
    pattern: string;
    /** The values around the field (its repeater card's, in a repeater). */
    context: Record<string, unknown>;
    /** Drawn inside a text input, rather than beside a label. */
    inline: boolean;
    onApply: (pattern: string, replacement: string) => void;
}) {
    const [open, setOpen] = useState(false);
    const [pattern, setPattern] = useState('');
    const [replacement, setReplacement] = useState('');
    const [samples, setSamples] = useState('');
    const [tested, setTested] = useState<Tested | null>(null);
    const [loading, setLoading] = useState(false);
    const followed = tester.samples_from ? context[tester.samples_from] : null;
    const samplesContext = typeof followed === 'string' && followed !== '' ? followed : tester.samples;

    const openTester = () => {
        const current = tester.replacement_field ? context[tester.replacement_field] : null;
        setPattern(tester.applies ? initialPattern : '');
        setReplacement(tester.applies && typeof current === 'string' ? current : '');
        setTested(null);
        setOpen(true);
    };

    const loadSamples = async () => {
        if (!samplesContext) {
            return;
        }
        const values = await getJson<string[]>(samplesRoute.url({ query: { context: samplesContext } }));
        setSamples(values.join('\n'));
    };

    const runTest = async () => {
        setLoading(true);
        try {
            setTested(
                await getJson<Tested>(testRoute.url({ query: { pattern, flags: tester.flags, replacement, samples } })),
            );
        } finally {
            setLoading(false);
        }
    };

    const matched = tested?.results.filter((row) => row.matches).length ?? 0;
    const trigger = inline ? (
        <Tooltip>
            <TooltipTrigger asChild>
                <InputGroupButton size="icon-xs" aria-label={__('Test')} onClick={openTester}>
                    <FlaskConical />
                </InputGroupButton>
            </TooltipTrigger>
            <TooltipContent>{__('Test')}</TooltipContent>
        </Tooltip>
    ) : (
        <Button type="button" variant="ghost" size="xs" className="h-auto px-1" onClick={openTester}>
            <FlaskConical />
            {__('Test')}
        </Button>
    );

    return (
        <>
            {trigger}
            <Sheet open={open} onOpenChange={setOpen}>
                <SheetContent className="w-full overflow-y-auto sm:max-w-2xl">
                    <SheetHeader>
                        <SheetTitle>{__('Regex Tester')}</SheetTitle>
                        <SheetDescription>
                            {__(
                                'Enter a pattern and sample values to preview matches and replacements before applying.',
                            )}
                        </SheetDescription>
                    </SheetHeader>
                    <FieldGroup className="px-4">
                        <Field>
                            <FieldLabel htmlFor="regex-tester-pattern">{__('Regex Pattern')}</FieldLabel>
                            <Input
                                id="regex-tester-pattern"
                                value={pattern}
                                placeholder={__('e.g. ^(US|UK|CA):\\s*')}
                                onChange={(event) => setPattern(event.target.value)}
                            />
                            <FieldDescription>
                                {__(
                                    'Do not include delimiters (e.g. write pattern, not /pattern/). Flags used: :flags.',
                                    {
                                        flags: tester.flags,
                                    },
                                )}
                            </FieldDescription>
                        </Field>
                        <Field>
                            <FieldLabel htmlFor="regex-tester-replacement">{__('Replace with')}</FieldLabel>
                            <Input
                                id="regex-tester-replacement"
                                value={replacement}
                                placeholder={__('Leave empty to test match-only')}
                                onChange={(event) => setReplacement(event.target.value)}
                            />
                        </Field>
                        <Field>
                            <div className="flex items-center justify-between gap-2">
                                <FieldLabel htmlFor="regex-tester-samples">{__('Sample data')}</FieldLabel>
                                {samplesContext && (
                                    <Button
                                        type="button"
                                        variant="ghost"
                                        size="xs"
                                        className="h-auto px-1"
                                        onClick={loadSamples}
                                    >
                                        <Download />
                                        {__('Load samples')}
                                    </Button>
                                )}
                            </div>
                            <Textarea
                                id="regex-tester-samples"
                                rows={6}
                                value={samples}
                                placeholder={__(
                                    'Paste sample values here, one per line\\ne.g.\\nUS: BBC One HD\\nUK: Sky News\\nSport FHD',
                                ).replaceAll('\\n', '\n')}
                                onChange={(event) => setSamples(event.target.value)}
                            />
                        </Field>
                        <div>
                            <Button type="button" onClick={runTest} disabled={loading}>
                                <Play />
                                {__('Run Test')}
                            </Button>
                        </div>
                        {tested?.error && (
                            <Alert variant="destructive">
                                <AlertTitle>{__('Invalid Pattern')}</AlertTitle>
                                <AlertDescription>{tested.error}</AlertDescription>
                            </Alert>
                        )}
                        {tested && !tested.error && (
                            <Field>
                                <FieldDescription>
                                    {__(':matched of :total samples matched', {
                                        matched: String(matched),
                                        total: String(tested.results.length),
                                    })}
                                </FieldDescription>
                                <div className="rounded-md border">
                                    <Table>
                                        <TableHeader>
                                            <TableRow>
                                                <TableHead className="w-2/5">{__('Input')}</TableHead>
                                                <TableHead className="w-1/5">{__('Status')}</TableHead>
                                                <TableHead className="w-2/5">{__('Output')}</TableHead>
                                            </TableRow>
                                        </TableHeader>
                                        <TableBody>
                                            {tested.results.map((row, index) => (
                                                <TableRow key={index}>
                                                    <TableCell className="font-mono text-xs whitespace-normal break-all">
                                                        {row.input}
                                                    </TableCell>
                                                    <TableCell>
                                                        <Badge variant={row.matches ? 'default' : 'secondary'}>
                                                            {row.matches ? __('Match') : __('No match')}
                                                        </Badge>
                                                    </TableCell>
                                                    <TableCell className="font-mono text-xs whitespace-normal break-all">
                                                        {row.output}
                                                    </TableCell>
                                                </TableRow>
                                            ))}
                                        </TableBody>
                                    </Table>
                                </div>
                            </Field>
                        )}
                    </FieldGroup>
                    <SheetFooter className="flex-row justify-start">
                        {tester.applies && (
                            <Button
                                type="button"
                                onClick={() => {
                                    onApply(pattern, replacement);
                                    setOpen(false);
                                }}
                            >
                                {__('Apply & Close')}
                            </Button>
                        )}
                        <Button type="button" variant="outline" onClick={() => setOpen(false)}>
                            {__(tester.applies ? 'Cancel' : 'Close')}
                        </Button>
                    </SheetFooter>
                </SheetContent>
            </Sheet>
        </>
    );
}
