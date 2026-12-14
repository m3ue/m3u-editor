import { Form, usePage } from '@inertiajs/react';

import { PasswordFields } from '@/components/password-fields';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { __ } from '@/lib/i18n';

/**
 * `ForcePasswordChange`: a user an admin flagged must choose a new password before going on.
 * It can't be closed; saving the password clears the flag.
 */
export function ForcePasswordChange() {
    const { must_change_password } = usePage().props;

    return (
        <Dialog open={must_change_password}>
            <DialogContent
                showCloseButton={false}
                onEscapeKeyDown={(event) => event.preventDefault()}
                onInteractOutside={(event) => event.preventDefault()}
                scrollBody
                className="max-h-[calc(100svh-2rem)] sm:max-w-md"
            >
                <Form action="/user/password" method="put" resetOnError className="grid gap-4">
                    {({ errors, processing }) => (
                        <>
                            <DialogHeader>
                                <DialogTitle>{__('Change your password')}</DialogTitle>
                                <DialogDescription>
                                    {__('You must choose a new password before continuing.')}
                                </DialogDescription>
                            </DialogHeader>
                            <PasswordFields errors={errors} />
                            <Button type="submit" disabled={processing}>
                                {__('Update password')}
                            </Button>
                        </>
                    )}
                </Form>
            </DialogContent>
        </Dialog>
    );
}
