import { toast } from 'sonner';

import { __ } from '@/lib/i18n';

/**
 * Visit options that say why a file didn't upload. A reverse proxy's own limit answers with a page
 * that isn't the app's, or closes the connection, and neither would show the user anything useful.
 */
export const uploadErrors = {
    onHttpException: (response: { status: number }) => {
        if (response.status !== 413) {
            return;
        }
        toast.error(__('Upload failed'), { description: __('The file is larger than the server or its reverse proxy accepts.') });
        return false;
    },
    onNetworkError: () => {
        toast.error(__('Upload failed'), {
            description: __('The connection closed before the upload finished. The file may be larger than a reverse proxy accepts.'),
        });
        return false;
    },
};
