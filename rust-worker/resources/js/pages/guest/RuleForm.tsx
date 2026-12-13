import { Head, Link } from '@inertiajs/react';
import { ArrowLeft } from 'lucide-react';

import { HeaderActions } from '@/components/resource/action-button';
import { ResourceForm } from '@/components/resource/resource-form';
import { Button } from '@/components/ui/button';
import { type PageProps } from '@/wayfinder/pages';

/** A recording rule's create and edit page (the guest panel's slide-overs). */
export default function RuleForm({ title, back, actions, form }: PageProps<'guest/RuleForm'>) {
    return (
        <div className="grid gap-4">
            <Head title={title} />
            <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex min-w-0 items-center gap-3">
                    <Button asChild size="sm" variant="outline">
                        <Link href={back.href}>
                            <ArrowLeft />
                            {back.label}
                        </Link>
                    </Button>
                    <h1 className="truncate text-xl font-semibold">{title}</h1>
                </div>
                <HeaderActions actions={actions} />
            </div>
            <ResourceForm form={form} />
        </div>
    );
}
