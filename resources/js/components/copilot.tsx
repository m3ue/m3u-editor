import { usePage } from '@inertiajs/react';
import {
    ArrowUp,
    Check,
    ChevronRight,
    CircleAlert,
    Copy,
    History,
    MessageCircleQuestion,
    Plus,
    ShieldAlert,
    Sparkles,
    ThumbsDown,
    ThumbsUp,
    Trash2,
    X,
} from 'lucide-react';
import { createContext, type KeyboardEvent, type ReactNode, useCallback, useContext, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';

import { Markdown } from '@/components/markdown';
import { Alert, AlertDescription } from '@/components/ui/alert';
import { Button } from '@/components/ui/button';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuLabel,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet';
import { Spinner } from '@/components/ui/spinner';
import { Textarea } from '@/components/ui/textarea';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { copyText } from '@/lib/clipboard';
import { fetchJson } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';

/** A tool call, as `crate::copilot::agent::CallView` sends it. */
type Call = {
    id: string;
    name: string;
    label: string;
    arguments: Record<string, unknown>;
    output: string | null;
    status: 'running' | 'pending' | 'approved' | 'executed' | 'rejected' | 'failed';
    reason: string | null;
    options: string[];
};

/** A message, as `crate::copilot::agent::MessageView` sends it. */
type Message = {
    id: string;
    role: 'user' | 'assistant';
    content: string;
    rating: string | null;
    context_tokens: number | null;
    tool_calls: Call[];
};

function formatDuration(totalSeconds: number): string {
    const seconds = Math.max(0, Math.floor(totalSeconds));
    if (seconds < 60) {
        return `${seconds}s`;
    }
    const minutes = Math.floor(seconds / 60);
    const remainder = seconds % 60;
    return remainder === 0 ? `${minutes}m` : `${minutes}m ${remainder}s`;
}

function formatTokens(count: number): string {
    if (count >= 1000) {
        const value = count / 1000;
        return `${value >= 10 ? Math.round(value) : value.toFixed(1)}k`;
    }
    return String(count);
}

type Conversation = { id: string; title: string; ago: string };

type StreamEvent =
    | { type: 'conversation'; id: string; title: string }
    | { type: 'message'; message: Message }
    | { type: 'tool'; message_id: string; call: Call }
    | { type: 'error'; message: string };

type CopilotState = { available: boolean; open: boolean; setOpen: (open: boolean) => void };

const Context = createContext<CopilotState>({ available: false, open: false, setOpen: () => {} });

/** Reads a server-sent event stream from a POST, handing each event to `onEvent`. */
async function stream(url: string, body: unknown, onEvent: (event: StreamEvent) => void): Promise<void> {
    const response = await fetchJson(url, { method: 'POST', body: JSON.stringify(body), headers: { Accept: 'text/event-stream' } });
    if (!response.ok || !response.body) {
        throw new Error(
            response.status === 409
                ? __('Nothing is waiting on you any more.')
                : __('The Copilot could not answer (:status).', { status: String(response.status) }),
        );
    }
    const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
    let buffer = '';
    for (;;) {
        const { value, done } = await reader.read();
        if (done) {
            break;
        }
        buffer += value;
        let boundary = buffer.indexOf('\n\n');
        while (boundary !== -1) {
            const chunk = buffer.slice(0, boundary);
            buffer = buffer.slice(boundary + 2);
            const data = chunk
                .split('\n')
                .filter((line) => line.startsWith('data:'))
                .map((line) => line.slice(5).trimStart())
                .join('\n');
            if (data && data !== '</stream>') {
                try {
                    onEvent(JSON.parse(data) as StreamEvent);
                } catch {
                    // Not one of the turn's events
                }
            }
            boundary = buffer.indexOf('\n\n');
        }
    }
}

/** The Copilot's chat for the whole app: one sheet, kept while pages change. */
export function CopilotProvider({ children }: { children: ReactNode }) {
    const { props } = usePage();
    const available = props.copilot !== null && props.copilot !== undefined;
    const [open, setOpen] = useState(false);
    return (
        <Context.Provider value={{ available, open, setOpen }}>
            {children}
            {available && (
                <CopilotSheet
                    open={open}
                    onOpenChange={setOpen}
                    quickActions={props.copilot?.quick_actions ?? []}
                    model={props.copilot?.model ?? null}
                    provider={props.copilot?.provider ?? null}
                    timeoutSeconds={props.copilot?.timeout_seconds ?? 0}
                />
            )}
        </Context.Provider>
    );
}

/** The header's button that opens the chat, while the user may use it. */
export function CopilotButton() {
    const { available, setOpen } = useContext(Context);
    if (!available) {
        return null;
    }
    return (
        <Tooltip>
            <TooltipTrigger asChild>
                <Button variant="ghost" size="icon" aria-label={__('AI Copilot')} onClick={() => setOpen(true)}>
                    <Sparkles />
                </Button>
            </TooltipTrigger>
            <TooltipContent>{__('AI Copilot')}</TooltipContent>
        </Tooltip>
    );
}

function CopilotSheet({
    open,
    onOpenChange,
    quickActions,
    model,
    provider,
    timeoutSeconds,
}: {
    open: boolean;
    onOpenChange: (open: boolean) => void;
    quickActions: { label: string; prompt: string }[];
    model: string | null;
    provider: string | null;
    timeoutSeconds: number;
}) {
    const [conversations, setConversations] = useState<Conversation[]>([]);
    const [conversation, setConversation] = useState<{ id: string; title: string } | null>(null);
    const [messages, setMessages] = useState<Message[]>([]);
    const [running, setRunning] = useState(false);
    const [elapsed, setElapsed] = useState(0);
    const [contextWindow, setContextWindow] = useState<number | null>(null);
    const [error, setError] = useState<string | null>(null);
    const [draft, setDraft] = useState('');
    const scroller = useRef<HTMLDivElement>(null);

    useEffect(() => {
        // Asked again after each turn: Ollama only says once it has loaded the model
        if (!open || running) {
            return;
        }
        let cancelled = false;
        void fetchJson('/copilot/context')
            .then(async (response) => (response.ok ? ((await response.json()) as { context_window: number | null }).context_window : null))
            .catch(() => null)
            .then((tokens) => {
                if (!cancelled) {
                    setContextWindow(tokens);
                }
            });
        return () => {
            cancelled = true;
        };
    }, [open, running, model, provider]);

    useEffect(() => {
        if (!running) {
            setElapsed(0);
            return;
        }
        const started = Date.now();
        setElapsed(0);
        const timer = window.setInterval(() => {
            setElapsed(Math.floor((Date.now() - started) / 1000));
        }, 1000);
        return () => window.clearInterval(timer);
    }, [running]);

    const modelSummary = [provider, model].filter(Boolean).join(' / ');
    const latestContextTokens =
        [...messages].reverse().find((message) => message.role === 'assistant' && message.context_tokens !== null && message.context_tokens > 0)
            ?.context_tokens ?? null;
    const contextUsage =
        contextWindow !== null && contextWindow > 0 && latestContextTokens !== null && latestContextTokens > 0
            ? {
                  used: latestContextTokens,
                  limit: contextWindow,
                  percent: Math.round((latestContextTokens / contextWindow) * 100),
              }
            : null;
    const nearTimeout = timeoutSeconds > 0 && elapsed >= timeoutSeconds * 0.8;

    const loadConversations = useCallback(async () => {
        const response = await fetchJson('/copilot/conversations');
        if (response.ok) {
            setConversations((await response.json()) as Conversation[]);
        }
    }, []);

    useEffect(() => {
        if (open) {
            void loadConversations();
        }
    }, [open, loadConversations]);

    useEffect(() => {
        if (!open) {
            return;
        }
        const frame = window.requestAnimationFrame(() => {
            const el = scroller.current;
            if (el) {
                el.scrollTop = el.scrollHeight;
            }
        });
        return () => window.cancelAnimationFrame(frame);
    }, [open, conversation?.id, messages, running]);

    const apply = useCallback((event: StreamEvent) => {
        if (event.type === 'conversation') {
            setConversation({ id: event.id, title: event.title });
        } else if (event.type === 'message') {
            setMessages((current) => [...current.filter((message) => message.id !== event.message.id), event.message]);
        } else if (event.type === 'tool') {
            setMessages((current) =>
                current.map((message) =>
                    message.id === event.message_id
                        ? {
                              ...message,
                              tool_calls: message.tool_calls.some((call) => call.id === event.call.id)
                                  ? message.tool_calls.map((call) => (call.id === event.call.id ? event.call : call))
                                  : [...message.tool_calls, event.call],
                          }
                        : message,
                ),
            );
        } else if (event.type === 'error') {
            setError(event.message);
        }
    }, []);

    const run = async (url: string, body: unknown) => {
        setRunning(true);
        setError(null);
        try {
            await stream(url, body, apply);
        } catch (failure) {
            setError(failure instanceof Error ? failure.message : String(failure));
        } finally {
            setRunning(false);
            void loadConversations();
        }
    };

    const waiting = messages.flatMap((message) => message.tool_calls).filter((call) => call.status === 'pending');
    const question = waiting.find((call) => call.name === 'ask_user');

    const send = (content: string) => {
        const text = content.trim();
        if (!text || running) {
            return;
        }
        setDraft('');
        // While the Copilot asks a question, what the user types answers it
        if (question && conversation) {
            void decide([{ id: question.id, approved: true, answer: text }]);
            return;
        }
        void run('/copilot/messages', { conversation_id: conversation?.id ?? null, content: text });
    };

    const decide = (decisions: { id: string; approved: boolean; answer?: string }[]) =>
        conversation ? run(`/copilot/conversations/${conversation.id}/decisions`, { decisions }) : Promise.resolve();

    const openConversation = async (id: string) => {
        if (running) {
            return;
        }
        const response = await fetchJson(`/copilot/conversations/${id}`);
        if (!response.ok) {
            toast.error(__('The conversation could not be loaded.'));
            return;
        }
        const thread = (await response.json()) as { id: string; title: string; messages: Message[] };
        setConversation({ id: thread.id, title: thread.title });
        setMessages(thread.messages);
        setError(null);
    };

    const startNew = () => {
        if (running) {
            return;
        }
        setConversation(null);
        setMessages([]);
        setError(null);
    };

    const remove = async (id: string) => {
        const response = await fetchJson(`/copilot/conversations/${id}`, { method: 'DELETE' });
        if (response.ok) {
            setConversations((await response.json()) as Conversation[]);
            if (conversation?.id === id) {
                startNew();
            }
        }
    };

    const rate = async (message: Message, rating: 'up' | 'down') => {
        const next = message.rating === rating ? null : rating;
        const response = await fetchJson(`/copilot/messages/${message.id}/rating`, { method: 'POST', body: JSON.stringify({ rating: next }) });
        if (response.ok) {
            setMessages((current) => current.map((other) => (other.id === message.id ? { ...other, rating: next } : other)));
        }
    };

    return (
        <Sheet open={open} onOpenChange={onOpenChange}>
            <SheetContent className="flex w-full flex-col gap-0 p-0 pb-[env(safe-area-inset-bottom)] data-[side=right]:w-full sm:max-w-2xl">
                <SheetHeader className="flex-row items-center gap-2 border-b p-3 pr-12">
                    <span className="flex size-8 shrink-0 items-center justify-center rounded-md bg-primary/10 text-primary">
                        <Sparkles className="size-4" />
                    </span>
                    <div className="grid min-w-0 flex-1">
                        <SheetTitle className="truncate text-base">{conversation?.title ?? __('AI Copilot')}</SheetTitle>
                        <SheetDescription className="truncate text-xs">
                            {modelSummary || (conversation ? __('AI Copilot') : __('Ask about your playlists, guide data and settings.'))}
                        </SheetDescription>
                    </div>
                    <DropdownMenu>
                        <Tooltip>
                            <TooltipTrigger asChild>
                                <DropdownMenuTrigger asChild>
                                    <Button variant="ghost" size="icon-sm" aria-label={__('Conversations')}>
                                        <History />
                                    </Button>
                                </DropdownMenuTrigger>
                            </TooltipTrigger>
                            <TooltipContent>{__('Conversations')}</TooltipContent>
                        </Tooltip>
                        <DropdownMenuContent align="end" className="max-h-96 w-80 overflow-y-auto">
                            <DropdownMenuLabel>{__('Conversations')}</DropdownMenuLabel>
                            <DropdownMenuSeparator />
                            {conversations.length === 0 && <p className="px-2 py-3 text-sm text-muted-foreground">{__('No conversations yet.')}</p>}
                            {conversations.map((item) => (
                                <DropdownMenuItem key={item.id} className="group gap-2" onSelect={() => void openConversation(item.id)}>
                                    <div className="grid min-w-0 flex-1">
                                        <span className={cn('truncate', item.id === conversation?.id && 'font-medium')}>{item.title}</span>
                                        <span className="text-xs text-muted-foreground">{item.ago}</span>
                                    </div>
                                    <Button
                                        variant="ghost"
                                        size="icon-xs"
                                        className="opacity-0 group-hover:opacity-100 group-focus:opacity-100"
                                        aria-label={__('Delete')}
                                        onClick={(event) => {
                                            event.stopPropagation();
                                            event.preventDefault();
                                            void remove(item.id);
                                        }}
                                    >
                                        <Trash2 />
                                    </Button>
                                </DropdownMenuItem>
                            ))}
                        </DropdownMenuContent>
                    </DropdownMenu>
                    <Tooltip>
                        <TooltipTrigger asChild>
                            <Button variant="ghost" size="icon-sm" aria-label={__('New conversation')} disabled={running} onClick={startNew}>
                                <Plus />
                            </Button>
                        </TooltipTrigger>
                        <TooltipContent>{__('New conversation')}</TooltipContent>
                    </Tooltip>
                </SheetHeader>

                <div ref={scroller} className="min-h-0 flex-1 overflow-y-auto">
                    {messages.length === 0 ? (
                        <EmptyState quickActions={quickActions} onPick={send} />
                    ) : (
                        <div className="grid grid-cols-1 gap-5 p-4">
                            {messages.map((message) =>
                                message.role === 'user' ? (
                                    <UserTurn key={message.id} message={message} running={running} onDecide={decide} />
                                ) : (
                                    <AssistantMessage key={message.id} message={message} onRate={rate} />
                                ),
                            )}
                            {running && (
                                <div
                                    className={cn(
                                        'flex items-center gap-2 text-sm',
                                        nearTimeout ? 'text-amber-600 dark:text-amber-400' : 'text-muted-foreground',
                                    )}
                                >
                                    <Spinner className="size-4" />
                                    {__('Thinking... :elapsed / :timeout', {
                                        elapsed: formatDuration(elapsed),
                                        timeout: formatDuration(timeoutSeconds),
                                    })}
                                </div>
                            )}
                            {error && (
                                <Alert variant="destructive">
                                    <CircleAlert />
                                    <AlertDescription className="min-w-0 break-words">{error}</AlertDescription>
                                </Alert>
                            )}
                        </div>
                    )}
                </div>

                <Composer
                    value={draft}
                    onChange={setDraft}
                    onSend={() => send(draft)}
                    disabled={running}
                    placeholder={question ? __('Type your answer...') : __('Ask the Copilot...')}
                    contextUsage={contextUsage}
                />
            </SheetContent>
        </Sheet>
    );
}

function EmptyState({ quickActions, onPick }: { quickActions: { label: string; prompt: string }[]; onPick: (prompt: string) => void }) {
    return (
        <div className="flex h-full flex-col items-center justify-center gap-4 p-8 text-center">
            <span className="flex size-12 items-center justify-center rounded-full bg-primary/10 text-primary">
                <Sparkles className="size-6" />
            </span>
            <div className="grid gap-1">
                <p className="font-medium">{__('How can I help?')}</p>
                <p className="text-sm text-muted-foreground">
                    {__('I can look things up, explain features from the docs, and make changes you approve.')}
                </p>
            </div>
            {quickActions.length > 0 && (
                <div className="flex max-w-md flex-wrap justify-center gap-2">
                    {quickActions.map((action) => (
                        <Button key={action.label} variant="outline" size="sm" className="rounded-full" onClick={() => onPick(action.prompt)}>
                            {action.label}
                        </Button>
                    ))}
                </div>
            )}
        </div>
    );
}

/** The user's message, then what the Copilot did for it: its tool calls, and any it waits on. */
function UserTurn({
    message,
    running,
    onDecide,
}: {
    message: Message;
    running: boolean;
    onDecide: (decisions: { id: string; approved: boolean; answer?: string }[]) => void;
}) {
    const pendingApprovals = message.tool_calls.filter((call) => call.status === 'pending' && call.name !== 'ask_user');
    return (
        <div className="grid grid-cols-1 gap-2">
            <div className="ml-auto max-w-[85%] rounded-2xl rounded-br-sm bg-primary px-3.5 py-2 text-sm break-words whitespace-pre-wrap text-primary-foreground">
                {message.content}
            </div>
            {message.tool_calls.length > 0 && (
                <div className="grid grid-cols-1 gap-1.5">
                    {message.tool_calls.map((call) =>
                        call.status === 'pending' ? (
                            <PendingCall key={call.id} call={call} disabled={running} onDecide={onDecide} />
                        ) : (
                            <ToolCall key={call.id} call={call} />
                        ),
                    )}
                </div>
            )}
            {pendingApprovals.length >= 2 && (
                <div className="flex items-center justify-between gap-2 rounded-lg border border-amber-500/50 bg-amber-500/5 px-3 py-2">
                    <span className="text-xs font-medium text-muted-foreground">
                        {__(':count approvals waiting', { count: pendingApprovals.length })}
                    </span>
                    <div className="flex gap-2">
                        <Button
                            size="sm"
                            variant="outline"
                            disabled={running}
                            onClick={() => onDecide(pendingApprovals.map((call) => ({ id: call.id, approved: false })))}
                        >
                            {__('Reject all')}
                        </Button>
                        <Button
                            size="sm"
                            disabled={running}
                            onClick={() => onDecide(pendingApprovals.map((call) => ({ id: call.id, approved: true })))}
                        >
                            {__('Approve all')}
                        </Button>
                    </div>
                </div>
            )}
        </div>
    );
}

const STATUS_ICONS = {
    running: <Spinner className="size-3.5" />,
    pending: <Spinner className="size-3.5" />,
    approved: <Check className="size-3.5 text-emerald-600 dark:text-emerald-400" />,
    executed: <Check className="size-3.5 text-emerald-600 dark:text-emerald-400" />,
    rejected: <X className="size-3.5 text-muted-foreground" />,
    failed: <CircleAlert className="size-3.5 text-destructive" />,
};

/** A tool call the Copilot made: its label, and what it sent and got back. */
function ToolCall({ call }: { call: Call }) {
    const question = call.name === 'ask_user';
    return (
        <Collapsible className="group/call rounded-lg border bg-muted/30 text-sm">
            <CollapsibleTrigger className="flex w-full items-start gap-2 px-3 py-1.5 text-left text-muted-foreground hover:text-foreground">
                <span className="flex h-5 shrink-0 items-center">{STATUS_ICONS[call.status]}</span>
                <span className="min-w-0 flex-1 break-words">
                    {question ? String(call.arguments.question ?? __('Ask the user')) : __(call.label)}
                    {call.status === 'approved' && <span className="ml-1.5 text-xs">({__('approved')})</span>}
                    {call.status === 'rejected' && <span className="ml-1.5 text-xs">({__('rejected')})</span>}
                </span>
                <span className="flex h-5 shrink-0 items-center">
                    <ChevronRight className="size-3.5 transition-transform group-data-[state=open]/call:rotate-90" />
                </span>
            </CollapsibleTrigger>
            <CollapsibleContent className="grid gap-2 border-t px-3 py-2">
                {Object.keys(call.arguments).length > 0 && (
                    <pre className="max-h-40 overflow-auto rounded bg-background p-2 text-xs break-words whitespace-pre-wrap">
                        {JSON.stringify(call.arguments, null, 2)}
                    </pre>
                )}
                {call.output && (
                    <pre className="max-h-64 overflow-auto rounded bg-background p-2 text-xs break-words whitespace-pre-wrap">{call.output}</pre>
                )}
            </CollapsibleContent>
        </Collapsible>
    );
}

/** A call waiting on the user: a change to approve or reject, or a question to answer. */
function PendingCall({
    call,
    disabled,
    onDecide,
}: {
    call: Call;
    disabled: boolean;
    onDecide: (decisions: { id: string; approved: boolean; answer?: string }[]) => void;
}) {
    if (call.name === 'ask_user') {
        return (
            <div className="grid grid-cols-1 gap-3 rounded-lg border border-primary/40 bg-primary/5 p-3">
                <p className="flex items-start gap-2 text-sm font-medium">
                    <MessageCircleQuestion className="mt-0.5 size-4 shrink-0 text-primary" />
                    <span className="min-w-0 break-words">{call.reason}</span>
                </p>
                {call.options.length > 0 && (
                    <div className="flex flex-wrap gap-2">
                        {call.options.map((option) => (
                            <Button
                                key={option}
                                size="sm"
                                variant="outline"
                                className="h-auto min-h-8 max-w-full py-1.5 text-left break-words whitespace-normal"
                                disabled={disabled}
                                onClick={() => onDecide([{ id: call.id, approved: true, answer: option }])}
                            >
                                {option}
                            </Button>
                        ))}
                    </div>
                )}
                <p className="text-xs text-muted-foreground">{__('Pick an answer, or type your own below.')}</p>
            </div>
        );
    }
    return (
        <div className="grid grid-cols-1 gap-3 rounded-lg border border-amber-500/50 bg-amber-500/5 p-3">
            <div className="flex items-start gap-2">
                <ShieldAlert className="mt-0.5 size-4 shrink-0 text-amber-600 dark:text-amber-400" />
                <div className="grid min-w-0 gap-0.5">
                    <p className="text-sm font-medium break-words">{__(call.label)}</p>
                    {call.reason && <p className="text-sm break-words text-muted-foreground">{call.reason}</p>}
                </div>
            </div>
            <pre className="max-h-48 overflow-auto rounded bg-background p-2 text-xs break-words whitespace-pre-wrap">
                {JSON.stringify(call.arguments, null, 2)}
            </pre>
            <div className="flex justify-end gap-2">
                <Button size="sm" variant="outline" disabled={disabled} onClick={() => onDecide([{ id: call.id, approved: false }])}>
                    {__('Reject')}
                </Button>
                <Button size="sm" disabled={disabled} onClick={() => onDecide([{ id: call.id, approved: true }])}>
                    {__('Approve')}
                </Button>
            </div>
        </div>
    );
}

function AssistantMessage({ message, onRate }: { message: Message; onRate: (message: Message, rating: 'up' | 'down') => void }) {
    return (
        <div className="group/answer grid gap-1">
            <Markdown source={message.content} className="text-sm leading-relaxed break-words" />
            <div className="flex items-center gap-0.5 text-muted-foreground opacity-0 transition-opacity group-hover/answer:opacity-100 focus-within:opacity-100">
                <Button variant="ghost" size="icon-xs" aria-label={__('Copy')} onClick={() => void copyText(message.content)}>
                    <Copy />
                </Button>
                <Button
                    variant="ghost"
                    size="icon-xs"
                    aria-label={__('Helpful')}
                    className={cn(message.rating === 'up' && 'text-foreground opacity-100')}
                    onClick={() => onRate(message, 'up')}
                >
                    <ThumbsUp />
                </Button>
                <Button
                    variant="ghost"
                    size="icon-xs"
                    aria-label={__('Not helpful')}
                    className={cn(message.rating === 'down' && 'text-foreground')}
                    onClick={() => onRate(message, 'down')}
                >
                    <ThumbsDown />
                </Button>
            </div>
        </div>
    );
}

function Composer({
    value,
    onChange,
    onSend,
    disabled,
    placeholder,
    contextUsage,
}: {
    value: string;
    onChange: (value: string) => void;
    onSend: () => void;
    disabled: boolean;
    placeholder: string;
    contextUsage: { used: number; limit: number; percent: number } | null;
}) {
    const keyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
        if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
            event.preventDefault();
            onSend();
        }
    };
    return (
        <div className="border-t p-3">
            <div className="relative rounded-xl border bg-background focus-within:ring-2 focus-within:ring-ring/50">
                <Textarea
                    value={value}
                    onChange={(event) => onChange(event.target.value)}
                    onKeyDown={keyDown}
                    placeholder={placeholder}
                    rows={2}
                    className="max-h-48 min-h-14 resize-none border-0 pr-12 shadow-none focus-visible:ring-0"
                />
                <Button
                    size="icon-sm"
                    className="absolute right-2 bottom-2 rounded-full"
                    disabled={disabled || value.trim() === ''}
                    aria-label={__('Send')}
                    onClick={onSend}
                >
                    <ArrowUp />
                </Button>
            </div>
            <div className="mt-1.5 flex items-center justify-between gap-2 px-1 text-[11px] text-muted-foreground">
                <p>{__('Enter to send, Shift+Enter for a new line. The Copilot can make mistakes.')}</p>
                {contextUsage && (
                    <span
                        className={cn(
                            'shrink-0 tabular-nums',
                            contextUsage.percent >= 90
                                ? 'text-destructive'
                                : contextUsage.percent >= 75
                                  ? 'text-amber-600 dark:text-amber-400'
                                  : undefined,
                        )}
                    >
                        {__(':used / :limit ctx (:percent%)', {
                            used: formatTokens(contextUsage.used),
                            limit: formatTokens(contextUsage.limit),
                            percent: String(contextUsage.percent),
                        })}
                    </span>
                )}
            </div>
        </div>
    );
}
