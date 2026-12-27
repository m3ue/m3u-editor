import 'filepond/dist/filepond.min.css';
import 'filepond-plugin-image-preview/dist/filepond-plugin-image-preview.min.css';
import '../../css/filepond.css';

import FilePondPluginFileValidateSize from 'filepond-plugin-file-validate-size';
import FilePondPluginFileValidateType from 'filepond-plugin-file-validate-type';
import FilePondPluginImagePreview from 'filepond-plugin-image-preview';
import { useEffect, useState } from 'react';
import { FilePond, registerPlugin } from 'react-filepond';

import { __ } from '@/lib/i18n';

registerPlugin(FilePondPluginFileValidateSize, FilePondPluginFileValidateType, FilePondPluginImagePreview);

/**
 * A file picker over FilePond (as Filament's `FileUpload`): drop or browse a file, checked against
 * the types `accept` lists (extensions such as `.csv` or MIME types such as `image/*`) and
 * the size it may be. The file stays in the browser; the form posts it with its other values.
 */
export function FileUpload({
    id,
    accept,
    maxMegabytes,
    required,
    value,
    onChange,
}: {
    id?: string;
    accept: string[];
    maxMegabytes?: number | null;
    required?: boolean;
    value: unknown;
    onChange: (file: File | null) => void;
}) {
    const [files, setFiles] = useState<File[]>([]);
    const [rejected, setRejected] = useState(false);

    // The form was reset (or saved): let go of the picked file too, unless it's one shown as rejected.
    useEffect(() => {
        if (!(value instanceof File) && files.length > 0 && !rejected) {
            setFiles([]);
        }
    }, [value, files.length, rejected]);

    const sizeHint = maxMegabytes ? __('Files can be up to :size.', { size: megabytes(maxMegabytes) }) : '';

    return (
        <>
            <FilePond
                id={id}
                files={files}
                allowMultiple={false}
                required={required}
                credits={false}
                acceptedFileTypes={accept.length > 0 ? accept : undefined}
                fileValidateTypeDetectType={(source: File, type: string) =>
                    Promise.resolve(
                        accept.includes(type) || accept.some((kind) => kind.endsWith('/*') && type.startsWith(kind.slice(0, -1)))
                            ? type
                            : extension(source.name),
                    )
                }
                fileSizeBase={1024}
                maxFileSize={maxMegabytes ? `${maxMegabytes}MB` : null}
                labelMaxFileSizeExceeded={__('File is too large')}
                labelMaxFileSize={sizeHint}
                labelIdle={__('Drag & drop your file or <span class="filepond--label-action">browse</span>')}
                labelFileTypeNotAllowed={__('This type of file is not allowed')}
                fileValidateTypeLabelExpectedTypes={accept.join(', ')}
                imagePreviewMaxHeight={160}
                // A file of a type or size not allowed stays listed with its error, but isn't posted.
                onaddfile={(error) => {
                    if (error) {
                        setRejected(true);
                        onChange(null);
                    }
                }}
                onupdatefiles={(items) => {
                    const picked = items.map((item) => item.file as File);
                    setRejected(false);
                    setFiles(picked);
                    onChange(picked[0] ?? null);
                }}
            />
            {sizeHint && <p className="text-xs text-muted-foreground">{sizeHint}</p>}
        </>
    );
}

function megabytes(size: number) {
    return size >= 1024 ? `${Number((size / 1024).toFixed(1))} GB` : `${size} MB`;
}

function extension(name: string) {
    const dot = name.lastIndexOf('.');
    return dot === -1 ? '' : name.slice(dot).toLowerCase();
}
