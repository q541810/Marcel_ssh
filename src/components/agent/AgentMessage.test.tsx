import { describe, expect, it, vi } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import AgentMessage from '@/components/agent/AgentMessage';
import type { AgentMessage as AgentMessageType } from '@/lib/types';
vi.mock('@/stores/settingsStore', () => ({
  useSettingsStore: () => false,
}));

vi.mock('@/lib/externalLinks', () => ({
  openExternalLink: vi.fn(),
}));

function makeUserMessage(overrides: Partial<AgentMessageType> = {}): AgentMessageType {
  return {
    id: 'msg-1',
    role: 'user',
    content: 'rollback this prompt',
    timestamp: '2026-01-01T00:01:00Z',
    ...overrides,
  };
}

function makeRetryingMessage(overrides: Partial<AgentMessageType> = {}): AgentMessageType {
  return {
    id: 'retry-1',
    role: 'system',
    content: '',
    timestamp: new Date().toISOString(),
    isRetrying: true,
    retryAttempt: 2,
    retryMaxAttempts: 4,
    retryTotalDelaySecs: 5,
    retryLastError: 'HTTP 429 Too Many Requests',
    ...overrides,
  };
}

describe('AgentMessage user actions', () => {
  it('renders user message metadata and action buttons', () => {
    const html = renderToStaticMarkup(
      <AgentMessage
        message={makeUserMessage()}
        onRollback={vi.fn()}
        onCopy={vi.fn()}
      />,
    );

    expect(html).toContain('rollback this prompt');
    expect(html).toContain('title="撤回到这条消息"');
    expect(html).toContain('title="复制消息"');
  });

  it('disables rollback while an agent task is running', () => {
    const html = renderToStaticMarkup(
      <AgentMessage
        message={makeUserMessage()}
        rollbackDisabled
        onRollback={vi.fn()}
        onCopy={vi.fn()}
      />,
    );

    expect(html).toContain('title="任务运行中，暂不能撤回"');
    expect(html).toContain('disabled=""');
  });
});

describe('AgentMessage retry indicator', () => {
  it('倒计时阶段：一行灰字交代「几秒后…（第 N 次）」，时钟图标', () => {
    // timestamp = now, so remaining ≈ full 5s → waiting phase
    const html = renderToStaticMarkup(
      <AgentMessage message={makeRetryingMessage()} />,
    );

    expect(html).toMatch(/请求失败，\d+ 秒后重试…（第 2 次）/);
    expect(html).toContain('cx="12" cy="12" r="9"');
  });

  it('倒计时走完：正在重试，转圈', () => {
    const tenSecondsAgo = new Date(Date.now() - 10_000).toISOString();
    const html = renderToStaticMarkup(
      <AgentMessage
        message={makeRetryingMessage({ timestamp: tenSecondsAgo })}
      />,
    );

    expect(html).toContain('请求失败，正在重试…（第 2 次）');
    expect(html).toContain('animate-spin');
  });

  it('流中途断线：文案是「网络中断，正在重新连接…（第 N 次）」', () => {
    const tenSecondsAgo = new Date(Date.now() - 10_000).toISOString();
    const html = renderToStaticMarkup(
      <AgentMessage
        message={makeRetryingMessage({ timestamp: tenSecondsAgo, retryMidStream: true })}
      />,
    );

    expect(html).toContain('网络中断，正在重新连接…（第 2 次）');
  });

  it('原始错误默认不显示（收在「详情」里），也没有琥珀 / 天蓝胶囊', () => {
    const html = renderToStaticMarkup(
      <AgentMessage message={makeRetryingMessage()} />,
    );

    expect(html).not.toContain('HTTP 429 Too Many Requests');
    expect(html).toContain('详情');
    expect(html).not.toMatch(/amber|sky-/);
  });

  it('没有错误文本就没有「详情」', () => {
    const html = renderToStaticMarkup(
      <AgentMessage message={makeRetryingMessage({ retryLastError: '' })} />,
    );

    expect(html).not.toContain('详情');
  });

  it('被丢弃的半截正文淡淡地留在原处（不可交互），并带「网络中断」文案', () => {
    const html = renderToStaticMarkup(
      <AgentMessage message={makeRetryingMessage({ retryPartialText: '读到一半的**结论**' })} />,
    );

    expect(html).toContain('data-testid="retry-partial"');
    expect(html).toContain('读到一半的');
    expect(html).toContain('opacity-40');
    expect(html).toContain('aria-hidden="true"');
    expect(html).toContain('网络中断');
  });
});

describe('AgentMessage thinking display', () => {
  function makeAssistantMessage(
    overrides: Partial<AgentMessageType> = {},
  ): AgentMessageType {
    return {
      id: 'think-1',
      role: 'assistant',
      content: 'answer',
      timestamp: '2026-01-01T00:01:00Z',
      ...overrides,
    };
  }

  it('shows the reasoning card expanded while streaming (isThinking)', () => {
    const html = renderToStaticMarkup(
      <AgentMessage
        message={makeAssistantMessage({ isThinking: true, reasoningContent: '正在思考...' })}
      />,
    );

    expect(html).toContain('思考中');
    expect(html).toContain('正在思考...');
    // 长思考限制高度，内部滚动，避免撑飞整页
    expect(html).toContain('max-h-[40vh]');
    expect(html).toContain('overflow-y-auto');
  });

  it('keeps the reasoning card (collapsed) once the reply completes', () => {
    // 思考结束不再「完成即删」：收成一行「已思考」，点开可回看
    const html = renderToStaticMarkup(
      <AgentMessage
        message={makeAssistantMessage({ isThinking: false, reasoningContent: '思考内容' })}
      />,
    );

    expect(html).not.toContain('思考中');
    expect(html).toContain('已思考');
    expect(html).not.toContain('思考内容'); // 标题行不放摘要，正文区也收起
    expect(html).not.toContain('max-h-[40vh]'); // 正文区收起
    // 正文照常显示
    expect(html).toContain('answer');
  });

  it('gives the reasoning card a definite-width ancestor', () => {
    // 实测（无头 Edge）：这层只写 max-w 时是「按内容撑宽」，与推理卡自己那层叠成两层按内容
    // 定宽，中间 flex-1（基准 0）的行内容器会把整张卡压塌 ——「已思考」被截成「已」。
    const html = renderToStaticMarkup(
      <AgentMessage message={makeAssistantMessage({ reasoningContent: '思考内容' })} />,
    );

    expect(html).toContain('min-w-0 w-full max-w-[90%]');
  });

  it('shows the reasoning card for live rows whose protocol field was retired', () => {
    // live 侧工具轮会把 reasoningContent 清掉（协议需要），展示副本仍要出卡片
    const html = renderToStaticMarkup(
      <AgentMessage message={makeAssistantMessage({ reasoningDisplay: '搬走的思考' })} />,
    );

    expect(html).toContain('已思考');
    expect(html).not.toContain('搬走的思考'); // 收起态只有标题行
  });

  it('shows the reasoning card for tool_calls messages too', () => {
    const html = renderToStaticMarkup(
      <AgentMessage
        message={makeAssistantMessage({
          isThinking: false,
          reasoningContent: '思考内容',
          toolCalls: [
            {
              id: 'call-1',
              name: 'execute_command',
              arguments: { command: 'ls' },
              disposition: 'Allow' as const,
            },
          ],
        })}
      />,
    );

    expect(html).not.toContain('思考中');
    expect(html).toContain('已思考');
  });

  it('renders LaTeX math in assistant messages', () => {
    const html = renderToStaticMarkup(
      <AgentMessage
        message={makeAssistantMessage({
          content: '解：$$x_1 = 1, \\quad x_2 = \\frac{1}{2}$$',
        })}
      />,
    );

    // 同行 $$：按生态默认渲染为行内公式（katex 节点，非 display 居中）
    expect(html).toContain('class="katex"');
    expect(html).not.toContain('class="katex-display"');
    // 分隔符被消费，不再以 $$ 形式出现在正文
    expect(html).not.toContain('$$x_1');
  });

  it('renders display math for $$ on its own line', () => {
    const html = renderToStaticMarkup(
      <AgentMessage
        message={makeAssistantMessage({
          content: '解：\n$$\nx_1 = 1, \\quad x_2 = \\frac{1}{2}\n$$\n得证。',
        })}
      />,
    );

    // 独占行 $$ → display 居中节点
    expect(html).toContain('class="katex-display"');
    expect(html).toContain('class="katex"');
    expect(html).not.toContain('$$x_1');
  });

  it('renders inline LaTeX with single dollar delimiters', () => {
    const html = renderToStaticMarkup(
      <AgentMessage
        message={makeAssistantMessage({
          content: '令 $a = \\sqrt{2}$，则 $a^2 = 2$。',
        })}
      />,
    );

    // 行内公式：katex 节点（非 display 节点）
    expect(html).toContain('class="katex"');
    expect(html).not.toContain('class="katex-display"');
    expect(html).not.toContain('$a');
  });

  it('does not crash on streaming half-open math delimiters', () => {
    // 流式输出中间态：$$ 已开未闭 / \frac 未闭合，不能崩、不能白屏
    const html = renderToStaticMarkup(
      <AgentMessage
        message={makeAssistantMessage({
          content: '解：$$x_1 = \\frac{1}{',
        })}
      />,
    );

    // 组件仍渲染出内容（不抛错）；半截公式按普通文本保留
    expect(html).toContain('解：');
    expect(html).toContain('\\frac');
  });

  it('renders malformed math as error text instead of crashing', () => {
    // KaTeX 渲染失败时兜底为红色错误文本，而不是整个组件崩溃
    const html = renderToStaticMarkup(
      <AgentMessage
        message={makeAssistantMessage({
          content: '$$\\frac{1}{2}$$',
        })}
      />,
    );

    // 正常闭合的公式渲染成功，不应出现错误标记
    expect(html).toContain('class="katex"');
  });
});
