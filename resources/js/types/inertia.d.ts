import { type SharedData } from '@/wayfinder/pages';

declare module '@inertiajs/core' {
    export interface InertiaConfig {
        sharedPageProps: SharedData;
        flashDataType: {
            toast?: {
                type: 'success' | 'error' | 'info' | 'warning';
                message: string;
                description?: string;
                persistent?: boolean;
            };
        };
    }
}
