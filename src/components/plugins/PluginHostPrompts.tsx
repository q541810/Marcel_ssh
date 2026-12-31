import {
  lazy, Suspense, useEffect, useLayoutEffect, useMemo, useRef, useState,
  type KeyboardEvent, type ReactNode,
} from 'react';
import { Puzzle, ShieldCheck } from 'lucide-react';
import { hostOperationLabels as labels, type HostOperation } from '@/lib/pluginHost';
import Button from '@/components/ui/Button';
import Modal from '@/components/ui/Modal';
import { useAnimatedClose } from '@/hooks/useAnimatedPresence';
import { handleEscapeLayer } from '@/hooks/useEscapeLayer';
import { HostPrompts, type HostNotice, type HostQuestion, type PromptApi } from './pluginUiRuntime';

const MobileSheet = import.meta.env.MARCEL_BUNDLED_PLATFORM === 'desktop'
  ? null : lazy(() => import('@/mobile/ui/MobileSheet'));

interface Prompt extends HostQuestion {
  answer: (value?: string) => void;
  sequence: number;
}

// 展示的是宿主承诺的操作，不可用插件声明的 label 替代。
const hints: Partial<Record<HostOperation, string>> = {
  'draft.read': '把当前草稿的文字交给此插件，不包含附件。',
  'draft.insert': '把下方文字放入当前草稿，不会发送。',
  'draft.replace': '用下方文字替换当前草稿。原文字将被覆盖，不会发送。',
  'draft.attach': '由你选择文件并加入当前对话的草稿。插件拿不到文件内容。',
  'chat.read': '把这条消息中允许读取的正文交给此插件。',
  'chat.quote': '把这条消息引用到当前草稿，不会发送。',
  'chat.send': '向当前对话发送下方内容。模型可能调用工具，也可能产生费用。',
  'model.list': '把可用的模型列表交给此插件，不包含凭据。',
  'model.ask': '将下方内容发送给当前模型，回复会交给此插件。可能产生费用。',
  'terminal.selection': '将你选中的终端文字交给此插件。请先检查是否包含密码或密钥。',
  'terminal.insert': '在下方修改命令并复制，粘贴前请检查内容。不会向终端发送字符。',
  'terminal.execute': '在这台机器的独立命令通道执行，不沿用终端当前目录，不代填 sudo 密码。插件只能得到退出状态。执行后取消只会停止等待，远端进程可能继续运行。',
  'files.selection': '将你选择的文件信息交给此插件，不包含文件内容。',
  'files.preview': '用 Marcel 打开当前文件。插件拿不到文件内容。',
  'files.upload': '由你选择文件，上传至指定位置。传输发起后可在传输中心查看。',
  'files.download': '下载当前选择的文件，保存位置由你确认。',
  'memory.search': '在当前记忆库查询下方内容，匹配的记忆会交给此插件。',
  'memory.add': '把下方内容写入当前记忆库。以后的对话可能用到它。',
  'task.status': '将当前对话的任务进度交给此插件。',
  'task.cancel': '停止当前任务。已执行的操作不会撤销。',
};

function preview(text: string) {
  // 保留换行和缩进，明确标出可能改变显示顺序的字符。
  return text.replace(/[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g,
    (char) => '\\u' + char.charCodeAt(0).toString(16).padStart(4, '0'));
}

function PromptBody({ prompt, close, closing, mobile, onAnimationEnd }: {
  prompt: Prompt; close: (answer?: string) => void; closing: boolean; mobile: boolean;
  onAnimationEnd: (event: AnimationEvent) => void;
}) {
  const body = useRef<HTMLDivElement>(null);
  const { entry, operation, target, input, options, reason } = prompt;
  const editing = operation === 'terminal.insert';
  const [draft, setDraft] = useState(editing ? input : '');
  const [shown, setShown] = useState(40);
  useLayoutEffect(() => {
    const container = body.current;
    const dialog = container?.closest<HTMLElement>('[role="dialog"]');
    const layer = dialog?.parentElement;
    if (!container || !dialog || !layer) return;
    // 宿主菜单应识别通过 portal 打开的确认层，不把它当作菜单外点击。
    layer.dataset.pluginHostPrompt = 'true';
    layer.dataset.pluginUiShell = 'true';
    dialog.setAttribute('aria-label', labels[operation]);
    dialog.addEventListener('animationend', onAnimationEnd);
    const trigger = document.activeElement;
    container.focus({ preventScroll: true });
    return () => {
      dialog.removeEventListener('animationend', onAnimationEnd);
      if (trigger instanceof HTMLElement && trigger.isConnected && dialog.contains(document.activeElement)) {
        trigger.focus({ preventScroll: true });
      }
    };
  }, [operation, onAnimationEnd]);

  function handleKey(event: KeyboardEvent) {
    event.stopPropagation();
    if (event.key === 'Escape') {
      if (!mobile) handleEscapeLayer(event.nativeEvent);
      else if (!event.repeat && !event.nativeEvent.isComposing) close();
    }
    if (event.key !== 'Tab' || closing) return;
    const controls = Array.from(event.currentTarget.querySelectorAll<HTMLElement>('button:enabled,textarea:enabled'));
    const edge = event.shiftKey ? controls[0] : controls[controls.length - 1];
    if (event.target === edge || event.target === event.currentTarget) {
      event.preventDefault();
      (event.shiftKey ? controls[controls.length - 1] : controls[0])?.focus();
    }
  }

  return (
    <div ref={body} tabIndex={-1} className="space-y-3 px-4 pb-4 text-body text-fg outline-none [overflow-wrap:anywhere]"
      onKeyDown={handleKey}>
      <div className="flex items-start gap-2 text-meta text-fg-secondary">
        <ShieldCheck size={16} aria-hidden className="shrink-0 text-indigo-400" />
        <div className="min-w-0">
          <span>本机插件 · <bdi>{entry.pluginName}</bdi></span>
          <div className="text-fg-tertiary">{entry.pluginId}</div>
        </div>
      </div>
      {target && <p className="font-medium">操作目标 · <bdi>{preview(target)}</bdi></p>}
      {options ? (
        <div className="space-y-1">
          {options.slice(0, shown).map(({ label, value }, index) => (
            <button type="button" key={index} disabled={closing} onClick={() => close(value)}
              className="pressable focus-ring block w-full rounded-lg bg-fill-soft px-3 py-2.5 text-left hover:bg-fill active:bg-fill-strong">
              <bdi>{label}</bdi>
            </button>
          ))}
          {shown < options.length && (
            <Button type="button" variant="ghost" disabled={closing}
              onClick={() => setShown((n) => n + 40)}>显示更多选项</Button>
          )}
        </div>
      ) : (
        <>
          <p>{hints[operation]}</p>
          {reason && <p className="whitespace-pre-wrap font-medium text-amber-500">{reason}</p>}
          {editing ? (
            <textarea aria-label="编辑命令" className="field w-full resize-y rounded-lg p-3 font-mono text-body"
              rows={4} spellCheck={false} disabled={closing} value={draft} onChange={(e) => setDraft(e.currentTarget.value)} />
          ) : (input || operation === 'draft.replace') && (
            <pre className="max-h-[35dvh] select-text overflow-y-auto whitespace-pre-wrap rounded-lg bg-fill-soft p-3 text-body [overflow-wrap:anywhere]">
              {input ? preview(input) : '（空白内容）'}
            </pre>
          )}
        </>
      )}
      <div className="flex flex-wrap justify-end gap-2">
        <Button type="button" variant="secondary" className="hit-area" disabled={closing}
          onClick={() => close()}>取消</Button>
        {!options && (
          <Button type="button" variant={operation === 'task.cancel' || operation === 'terminal.execute' ? 'danger' : 'primary'}
            className="hit-area" disabled={closing || (editing && !draft.trim())} onClick={() => close(draft)}>
            {editing ? '复制命令' : operation === 'terminal.execute' ? '确认执行' : '允许一次'}
          </Button>
        )}
      </div>
    </div>
  );
}

function HostPrompt({ prompt, mobile, remove }: {
  prompt: Prompt; mobile: boolean; remove: () => void;
}) {
  const { closing, requestClose, onAnimationEnd } = useAnimatedClose(remove);
  const Shell = mobile && MobileSheet ? MobileSheet : Modal;
  function close(value?: string) {
    prompt.answer(value);
    requestClose();
  }
  return (
    <Suspense fallback={null}>
      <Shell title={labels[prompt.operation]} open={!closing} onClose={() => close()}>
        <PromptBody prompt={prompt} mobile={mobile} closing={closing} close={close} onAnimationEnd={onAnimationEnd} />
      </Shell>
    </Suspense>
  );
}

/** 确认层在宿主渲染树最外侧。不能让插件改写文案、盖住确认，或让点击冒泡到消息行。 */
export function PluginHostPrompts({ children, mobile }: { children: ReactNode; mobile: boolean }) {
  const current = useRef<Prompt | null>(null);
  const sequence = useRef(0);
  const [prompt, setPrompt] = useState<Prompt>();
  const [notice, setNotice] = useState<HostNotice>();
  const api = useMemo<PromptApi>(() => ({
    notify: setNotice,
    ask(question, signal) {
      if (signal.aborted || current.current) return Promise.resolve(undefined);
      return new Promise((resolve) => {
        const abort = () => {
          job.answer();
          setPrompt((item) => item === job ? undefined : item);
        };
        const job: Prompt = {
          ...question, sequence: ++sequence.current,
          answer(value) {
            if (current.current !== job) return;
            current.current = null;
            signal.removeEventListener('abort', abort);
            resolve(value);
          },
        };
        current.current = job;
        signal.addEventListener('abort', abort, { once: true });
        setPrompt(job);
      });
    },
  }), []);

  useLayoutEffect(() => () => current.current?.answer(), []);
  useEffect(() => {
    if (!notice) return;
    const timer = setTimeout(() => setNotice(undefined), 4500);
    return () => clearTimeout(timer);
  }, [notice]);

  return (
    <HostPrompts.Provider value={api}>
      {children}
      {prompt && (
        <HostPrompt key={prompt.sequence} mobile={mobile} prompt={prompt}
          remove={() => setPrompt((item) => item === prompt ? undefined : item)} />
      )}
      {notice && !prompt && (
        <div role="status" className="pointer-events-none fixed inset-x-4 bottom-[max(4rem,var(--ime-bottom,0px))] z-[70] mx-auto flex w-fit max-w-[min(32rem,90vw)] items-start gap-2 rounded-xl surface-glass px-3 py-2 text-body text-fg">
          <Puzzle size={16} aria-hidden className="shrink-0 text-fg-secondary" />
          <div className="min-w-0">
            <div className="truncate text-meta text-fg-secondary">本机插件 · <bdi>{notice.plugin}</bdi></div>
            <bdi className="line-clamp-3 [overflow-wrap:anywhere]">{notice.text}</bdi>
          </div>
        </div>
      )}
    </HostPrompts.Provider>
  );
}
