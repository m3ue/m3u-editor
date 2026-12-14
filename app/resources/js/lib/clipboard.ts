/**
 * Copies text to the clipboard. The Clipboard API only exists in a secure context (HTTPS or
 * localhost), so on a plain-http LAN or `.test` address this falls back to selecting the text
 * in a hidden textarea and `execCommand('copy')`, as the old panel's `copy-to-clipboard` did.
 */
export async function copyText(text: string): Promise<boolean> {
    if (window.isSecureContext && navigator.clipboard?.writeText) {
        try {
            await navigator.clipboard.writeText(text);
            return true;
        } catch {
            // Denied (or not focused): try the fallback below
        }
    }
    const textarea = document.createElement('textarea');
    textarea.value = text;
    textarea.setAttribute('readonly', '');
    textarea.style.position = 'fixed';
    textarea.style.top = '0';
    textarea.style.left = '-9999px';
    textarea.style.opacity = '0';
    // A dialog traps focus, so the textarea goes inside the open one
    const host = document.activeElement?.closest('[role="dialog"]') ?? document.body;
    host.appendChild(textarea);
    textarea.focus();
    textarea.select();
    textarea.setSelectionRange(0, text.length);
    let copied = false;
    try {
        copied = document.execCommand('copy');
    } finally {
        host.removeChild(textarea);
    }
    return copied;
}
