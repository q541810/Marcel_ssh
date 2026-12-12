import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import type { AgentTaskPlan } from '@/lib/types';
import PlanList from './PlanList';

const { plan } = vi.hoisted(() => ({
  plan: {
    taskId: 't',
    items: [{ id: '1', title: '迁移网站', status: 'in_progress' }],
    currentIndex: 0,
  } as AgentTaskPlan,
}));

vi.mock('@/stores/conversationStore', () => ({
  useConversationStore: () => 'c',
}));
vi.mock('@/stores/taskStore', () => ({
  useTaskStore: (select: (state: {
    tasks: Record<string, { id: string; conversationId: string; status: string }>;
    plans: Record<string, AgentTaskPlan>;
  }) => AgentTaskPlan | null) =>
    select({
      tasks: { t: { id: 't', conversationId: 'c', status: 'executing' } },
      plans: { t: plan },
    }),
}));

describe('PlanList', () => {
  it('验收标准单独显示，不计入执行进度', () => {
    plan.acceptanceCriteria = ['原地址能访问', '图片能加载'];
    const html = renderToStaticMarkup(<PlanList />);
    expect(html).toContain('验收标准');
    expect(html).toContain('原地址能访问');
    expect(html).toContain('图片能加载');
    expect(html).toContain('0/1');
  });

  it('旧计划和已清空的标准都不占位置', () => {
    for (const goals of [undefined, []]) {
      plan.acceptanceCriteria = goals;
      const html = renderToStaticMarkup(<PlanList />);
      expect(html).toContain('迁移网站');
      expect(html).not.toContain('验收标准');
    }
  });
});
