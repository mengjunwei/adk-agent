import { Link, useParams } from 'react-router';
import { useApi } from '@/api/context';
import { useSession, useRunStream } from '@/api/hooks';
import { ChatProvider, useChatState } from '@/state/chat';
import { MessageList } from '@/components/MessageList';
import { Composer } from '@/components/Composer';

export function ChatPage() {
  const { id } = useParams();
  const client = useApi();
  const sessionId = id ?? '';
  return (
    <ChatProvider>
      <ChatInner sessionId={sessionId} clientKey={client} />
    </ChatProvider>
  );
}

function ChatInner(props: { sessionId: string; clientKey: unknown }) {
  const client = useApi();
  void props.clientKey;
  useSession(client, props.sessionId);
  const state = useChatState();
  const run = useRunStream(client, props.sessionId);
  return (
    <div className="flex h-screen flex-col bg-canvas">
      <header className="flex items-center justify-between border-b border-slate-200 bg-surface px-4 py-2">
        <div className="flex items-center gap-3">
          <Link to="/" className="text-sm text-brand-700">
            ← 返回
          </Link>
          <h1 className="text-sm font-semibold">会话 {props.sessionId.slice(0, 8)}</h1>
        </div>
        <Link to={`/sessions/${props.sessionId}/settings`} className="text-sm text-brand-700">
          会话设置
        </Link>
      </header>
      <MessageList items={state.items} />
      <Composer
        running={state.running}
        onSend={(text) => void run.start(text)}
        onSteer={(text) => void run.steer(text)}
        onCancel={run.cancel}
      />
    </div>
  );
}
