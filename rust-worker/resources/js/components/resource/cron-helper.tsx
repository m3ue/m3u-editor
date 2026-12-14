import { CalendarDays, Clock, ExternalLink } from 'lucide-react';
import { useEffect, useState } from 'react';

import { show as cronHelper } from '@/actions/app/http/handlers/ui/resource/cron_helper';
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert';
import { Button } from '@/components/ui/button';
import { Field, FieldDescription, FieldGroup, FieldLabel } from '@/components/ui/field';
import { Input } from '@/components/ui/input';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Sheet, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { __ } from '@/lib/i18n';
import { type Choice } from '@/wayfinder/pages';

/** What `/cron-helper` says about an expression. */
type Schedule = { valid: boolean; description: string; runs: string[] };

async function fetchSchedule(expression: string): Promise<Schedule> {
    const response = await fetch(cronHelper.url({ query: { expression } }), {
        headers: { Accept: 'application/json' },
        credentials: 'same-origin',
    });
    return (await response.json()) as Schedule;
}

/**
 * The cron helper (`CronHelperAction`): a "Helper" button that opens a panel to build an
 * expression from presets, read it in words, preview its next runs, and apply it to the field.
 */
export function CronHelper({
    value,
    presets,
    onApply,
}: {
    value: string;
    presets: Choice[];
    onApply: (expression: string) => void;
}) {
    const [open, setOpen] = useState(false);
    const [expression, setExpression] = useState(value);
    const [description, setDescription] = useState('');
    const [preview, setPreview] = useState<Schedule | null>(null);
    const [loading, setLoading] = useState(false);

    // The description follows the expression, half a second after typing stops
    useEffect(() => {
        if (!open) {
            return;
        }
        let current = true;
        const timer = setTimeout(() => {
            fetchSchedule(expression)
                .then((schedule) => current && setDescription(schedule.description))
                .catch(() => current && setDescription(''));
        }, 500);
        return () => {
            current = false;
            clearTimeout(timer);
        };
    }, [expression, open]);

    const openHelper = () => {
        setExpression(value);
        setPreview(null);
        setOpen(true);
    };

    const runPreview = async () => {
        setLoading(true);
        try {
            setPreview(await fetchSchedule(expression));
        } finally {
            setLoading(false);
        }
    };

    return (
        <>
            <Button type="button" variant="ghost" size="xs" className="h-auto px-1" onClick={openHelper}>
                <Clock />
                {__('Helper')}
            </Button>
            <Sheet open={open} onOpenChange={setOpen}>
                <SheetContent className="w-full overflow-y-auto sm:max-w-2xl">
                    <SheetHeader>
                        <SheetTitle>{__('Cron Schedule Helper')}</SheetTitle>
                        <SheetDescription>
                            {__('Build and preview your cron schedule before applying it.')}
                        </SheetDescription>
                    </SheetHeader>
                    <FieldGroup className="px-4">
                        <Field>
                            <div className="flex items-center justify-between gap-2">
                                <FieldLabel htmlFor="cron-helper-expression">{__('Cron Expression')}</FieldLabel>
                                <Button variant="link" size="xs" className="h-auto px-0" asChild>
                                    <a href="https://crontab.guru" target="_blank" rel="noopener">
                                        {__('CRON Example')}
                                        <ExternalLink />
                                    </a>
                                </Button>
                            </div>
                            <Input
                                id="cron-helper-expression"
                                value={expression}
                                placeholder={__('0 */6 * * *')}
                                onChange={(event) => {
                                    setExpression(event.target.value);
                                    setPreview(null);
                                }}
                            />
                            <FieldDescription>
                                {description || __('Format: minute  hour  day  month  weekday')}
                            </FieldDescription>
                        </Field>
                        <Field>
                            <FieldLabel htmlFor="cron-helper-preset">{__('Common presets')}</FieldLabel>
                            <Select
                                value=""
                                onValueChange={(preset) => {
                                    setExpression(preset);
                                    setPreview(null);
                                }}
                            >
                                <SelectTrigger id="cron-helper-preset" className="w-full">
                                    <SelectValue placeholder={__('Select a preset to fill the expression…')} />
                                </SelectTrigger>
                                <SelectContent>
                                    {presets.map((preset) => (
                                        <SelectItem key={preset.value} value={preset.value}>
                                            {__(preset.label)}
                                        </SelectItem>
                                    ))}
                                </SelectContent>
                            </Select>
                        </Field>
                        <div>
                            <Button type="button" onClick={runPreview} disabled={loading}>
                                <CalendarDays />
                                {__('Preview Schedule')}
                            </Button>
                        </div>
                        {preview && !preview.valid && (
                            <Alert variant="destructive">
                                <AlertTitle>{__('Invalid Expression')}</AlertTitle>
                                <AlertDescription>
                                    {__('The cron expression is not valid. Please check the syntax and try again.')}
                                </AlertDescription>
                            </Alert>
                        )}
                        {preview?.valid && (
                            <Field>
                                <FieldLabel>{__('Preview')}</FieldLabel>
                                <div className="rounded-md border">
                                    <Table>
                                        <TableHeader>
                                            <TableRow>
                                                <TableHead>{__('Run')}</TableHead>
                                                <TableHead>{__('Date & Time')}</TableHead>
                                            </TableRow>
                                        </TableHeader>
                                        <TableBody>
                                            {preview.runs.map((run, index) => (
                                                <TableRow key={run}>
                                                    <TableCell>
                                                        {index === 0 ? __('Next run') : `#${index + 1}`}
                                                    </TableCell>
                                                    <TableCell>{run}</TableCell>
                                                </TableRow>
                                            ))}
                                        </TableBody>
                                    </Table>
                                </div>
                            </Field>
                        )}
                    </FieldGroup>
                    <SheetFooter className="flex-row justify-start">
                        <Button
                            type="button"
                            onClick={() => {
                                onApply(expression);
                                setOpen(false);
                            }}
                        >
                            {__('Apply & Close')}
                        </Button>
                        <Button type="button" variant="outline" onClick={() => setOpen(false)}>
                            {__('Cancel')}
                        </Button>
                    </SheetFooter>
                </SheetContent>
            </Sheet>
        </>
    );
}
