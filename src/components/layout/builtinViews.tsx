import { Bug, Terminal, Wand, Plug, Settings } from 'lucide-react';
import type { ViewProvider } from '@/lib/types';
import { useViewStore } from '@/stores/viewStore';

export function registerBuiltinViews(): void {
  const store = useViewStore.getState();
  const providers: ViewProvider[] = [
    {
      id: 'builtin.sessions',
      mount: 'sidebar',
      title: '会话',
      icon: <Terminal className="w-5 h-5" />,
      navGroup: 'top',
      order: 10,
      component: async () => ({
        default: (await import('@/components/connection/ConnectionList')).default,
      }),
    },
    {
      id: 'builtin.skills',
      mount: 'sidebar',
      title: 'Skill',
      icon: <Wand className="w-5 h-5" />,
      navGroup: 'top',
      order: 20,
      component: async () => ({
        default: (await import('@/components/skill/SkillList')).default,
      }),
    },
    {
      id: 'builtin.mcp',
      mount: 'sidebar',
      title: '自定义 MCP',
      icon: <Plug className="w-5 h-5" />,
      navGroup: 'top',
      order: 30,
      component: async () => ({
        default: (await import('@/components/mcp/McpList')).default,
      }),
    },
    {
      id: 'builtin.terminal',
      mount: 'center',
      title: '终端',
      icon: <Terminal className="w-5 h-5" />,
      order: 10,
      component: async () => ({
        default: (await import('@/components/terminal/Terminal')).default,
      }),
    },
    {
      id: 'builtin.settings',
      mount: 'center',
      title: '设置',
      icon: <Settings className="w-5 h-5" />,
      navGroup: 'bottom',
      order: 20,
      exclusive: true,
      component: async () => ({
        default: (await import('@/components/settings/Settings')).default,
      }),
    },
    {
      id: 'builtin.debug',
      mount: 'center',
      title: '调试',
      icon: <Bug className="w-5 h-5" />,
      order: 30,
      exclusive: true,
      component: async () => ({
        default: (await import('@/components/debug/DebugPage')).default,
      }),
    },
    {
      id: 'builtin.agent',
      mount: 'agent',
      title: 'Agent',
      icon: <Wand className="w-5 h-5" />,
      order: 10,
      component: async () => ({
        default: (await import('@/components/agent/AgentPanel')).default,
      }),
    },
  ];
  for (const p of providers) store.register(p);
}
