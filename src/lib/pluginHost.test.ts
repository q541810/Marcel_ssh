import { describe, expect, it } from 'vitest';
import { hostOperationLabels, supportsHostOperationAt, type HostOperation } from './pluginHost';

const conversation = [
  'draft.read', 'draft.insert', 'draft.replace', 'draft.attach', 'chat.send',
  'model.list', 'model.ask', 'task.status', 'task.cancel', 'memory.search', 'memory.add',
];
const terminal = ['terminal.selection', 'terminal.insert', 'terminal.execute', 'terminal.inspect'];
const file = ['files.selection', 'files.preview', 'files.upload', 'files.download', 'files.list', 'files.mkdir', 'files.rename'];
const local = ['ui.open', 'ui.menu', 'ui.notify'];
const operations = Object.keys(hostOperationLabels) as HostOperation[];

describe('宿主操作的目标范围', () => {
  it.each([
    { slots: ['agent.input.left', 'agent.input.right', 'agent.composer', 'agent.timeline'], expected: conversation },
    { slots: ['agent.message.body', 'agent.message.after'], expected: [...conversation, 'chat.read', 'chat.quote'] },
    { slots: ['terminal.toolbar', 'terminal.tab', 'terminal.menu'], expected: terminal },
    { slots: ['files.menu', 'files.preview'], expected: file },
    {
      slots: [
        'app.workspace', 'app.status', 'app.command', 'app.floating', 'app.sidebar', 'settings.page',
        'agent.tool.body', 'agent.tool.after', 'agent.card', 'plugin:other:tools',
      ],
      expected: [],
    },
  ])('按入口核对可用按钮 $slots', ({ slots, expected }) => {
    for (const slot of slots) {
      expect(operations.filter((op) => supportsHostOperationAt(slot, op)).sort(), slot)
        .toEqual([...local, ...expected].sort());
    }
  });
});
