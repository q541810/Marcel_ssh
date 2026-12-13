import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { QuickCommand } from '@/lib/types';
import { commandsForConnection, useQuickCommandStore } from './quickCommandStore';

const { quickCommandList, sshSendInput } = vi.hoisted(() => ({
  quickCommandList: vi.fn(),
  sshSendInput: vi.fn(),
}));
vi.mock('@/lib/tauri', () => ({ quickCommandList, sshSendInput }));

function command(key: string): QuickCommand {
  return {
    id: key,
    name: key,
    commands: ['pwd'],
    intervalMs: 0,
    insertOnly: false,
    sessionKey: key,
    scope: 'session',
    createdAt: '',
    updatedAt: '',
  };
}

describe('多会话快捷命令', () => {
  beforeEach(() => {
    vi.resetAllMocks();
    useQuickCommandStore.setState(useQuickCommandStore.getInitialState());
  });

  it('切到 Debian 立即隐藏远端命令，较慢的旧请求不能覆盖当前标签', async () => {
    const state = useQuickCommandStore.getState;
    const remote = command('ssh');
    const local = command('linux:dev');
    useQuickCommandStore.setState({ lastSessionKey: 'ssh', commands: [remote] });
    expect(commandsForConnection(state(), local.id)).toEqual([]);
    let finish!: (result: QuickCommand[]) => void;
    quickCommandList.mockReturnValueOnce(
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    const old = state().load(remote.id);
    quickCommandList.mockResolvedValueOnce([local]);
    const current = state().load(local.id);
    expect(commandsForConnection(state(), local.id)).toEqual([]);
    await current;
    finish([remote]);
    await old;
    expect(commandsForConnection(state(), local.id)).toEqual([local]);
    expect(state().loading).toBe(false);
  });

  it('相同服务器的多个标签可同时执行，不会重复发送或把下一行发给其他标签', async () => {
    const state = useQuickCommandStore.getState;
    let finish!: () => void;
    sshSendInput.mockReturnValueOnce(
      new Promise<void>((resolve) => {
        finish = resolve;
      }),
    );
    const first = state().execute({ ...command('ssh'), commands: ['pwd', 'ls'] }, 'one');
    await state().execute(command('ssh'), 'one');
    await state().execute(command('ssh'), 'two');
    expect(state().executingBySession).toEqual({ one: 'ssh' });
    finish();
    await first;
    expect(sshSendInput.mock.calls).toEqual([
      ['one', 'pwd\n'],
      ['two', 'pwd\n'],
      ['one', 'ls\n'],
    ]);
    expect(state().executingBySession).toEqual({});
  });
});
