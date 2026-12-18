import { type KeyboardEvent, type ReactNode } from 'react';

import { SignalFlow, signalHalo } from '@/components/signal-flow';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';

/**
 * A guest page (sign-in, the two-factor challenge): the artwork beside its card on a wide screen,
 * or behind it on a narrow one, and the card with the logo, a title, and its form.
 */
export function AuthCard({ title, description, children }: { title: string; description?: string; children: ReactNode }) {
    return (
        <div className="relative grid min-h-svh lg:grid-cols-[1.15fr_1fr]">
            <div className="absolute inset-0 overflow-hidden bg-card lg:relative lg:m-3 lg:rounded-3xl lg:border lg:shadow-sm lg:dark:shadow-none">
                <SignalFlow variant="hero" />
                <div className={cn('absolute bottom-8 left-8 hidden max-w-sm text-foreground lg:block dark:text-white', signalHalo, 'absolute')}>
                    <div className="flex items-center gap-3">
                        <img src="/logo.svg" alt="" className="size-10" />
                        <span className="text-2xl font-semibold tracking-tight">{__('M3U Editor')}</span>
                    </div>
                    <p className="mt-3 text-sm text-muted-foreground dark:text-white/70">
                        {__('Your playlists, guides and library, all in one place.')}
                    </p>
                </div>
            </div>
            <div className="relative flex items-center justify-center p-6">
                <Card className="w-full max-w-sm bg-card/90 backdrop-blur lg:border-0 lg:bg-transparent lg:shadow-none lg:backdrop-blur-none">
                    <CardHeader className="items-center text-center">
                        <img src="/logo.svg" alt="" className="mx-auto mb-2 size-12" />
                        <CardTitle className="text-xl">{title}</CardTitle>
                        <CardDescription>{description ?? 'M3U Editor'}</CardDescription>
                    </CardHeader>
                    <CardContent>{children}</CardContent>
                </Card>
            </div>
        </div>
    );
}

/**
 * Enter in a field submits, as a form's implicit submission should. Password manager
 * extensions that overlay the fields can swallow the browser's own, so it's asked for here
 * (`requestSubmit()` still checks the required fields first). A checkbox counts too: the
 * shadcn one is a button, which ignores Enter.
 */
export function submitOnEnter(event: KeyboardEvent<HTMLFormElement>) {
    const target = event.target;
    const isField = target instanceof HTMLInputElement || (target instanceof HTMLElement && target.getAttribute('role') === 'checkbox');
    if (event.key === 'Enter' && isField) {
        event.preventDefault();
        event.currentTarget.requestSubmit();
    }
}
