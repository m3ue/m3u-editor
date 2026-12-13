import { Form, Head } from '@inertiajs/react';
import { Lock } from 'lucide-react';

import { EpgViewer } from '@/components/epg-viewer';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Field, FieldError, FieldGroup, FieldLabel } from '@/components/ui/field';
import { Input } from '@/components/ui/input';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** Live TV: the playlist's guide, or the sign-in with its Xtream login first. */
export default function Live({ shell, viewer, username }: PageProps<'guest/Live'>) {
    if (viewer) {
        return (
            <>
                <Head title={__('Live TV')} />
                <EpgViewer viewer={viewer} />
            </>
        );
    }

    return (
        <div className="mx-auto max-w-md py-6">
            <Head title={__('Playlist Login')} />
            <Card>
                <CardHeader>
                    <CardTitle className="flex items-center gap-2">
                        <Lock className="size-4" />
                        {__('Playlist Login')}
                    </CardTitle>
                    <CardDescription>{__('Use the playlist Xtream API username and password to login.')}</CardDescription>
                </CardHeader>
                <CardContent>
                    <Form action={`/playlist/v/${shell.uuid}/login`} method="post" resetOnError={['password']}>
                        {({ errors, processing }) => (
                            <FieldGroup>
                                <Field data-invalid={!!errors.username}>
                                    <FieldLabel htmlFor="username">{__('Username')}</FieldLabel>
                                    <Input id="username" name="username" defaultValue={username} autoComplete="username" required autoFocus />
                                    {errors.username && <FieldError>{errors.username}</FieldError>}
                                </Field>
                                <Field data-invalid={!!errors.password}>
                                    <FieldLabel htmlFor="password">{__('Password')}</FieldLabel>
                                    <Input id="password" name="password" type="password" autoComplete="current-password" required />
                                    {errors.password && <FieldError>{errors.password}</FieldError>}
                                </Field>
                                <Button type="submit" disabled={processing} className="w-full">
                                    {__('Login')}
                                </Button>
                            </FieldGroup>
                        )}
                    </Form>
                </CardContent>
            </Card>
        </div>
    );
}
