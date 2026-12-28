import { beforeEach, describe, it, expect } from 'vitest';
import { useViewStore, byMount, byNavGroup } from '@/stores/viewStore';
import type { ViewProvider } from '@/lib/types';

function makeProvider(overrides: Partial<ViewProvider> & { id: string }): ViewProvider {
  return {
    mount: 'sidebar',
    title: overrides.id,
    icon: null,
    order: 10,
    component: async () => ({ default: () => null }),
    ...overrides,
  };
}

describe('viewStore', () => {
  beforeEach(() => {
    useViewStore.setState({ providers: [] });
  });

  it('register adds a new provider', () => {
    const p = makeProvider({ id: 'a' });
    useViewStore.getState().register(p);
    expect(useViewStore.getState().providers).toHaveLength(1);
    expect(useViewStore.getState().providers[0].id).toBe('a');
  });

  it('register overwrites existing provider with same id', () => {
    const p1 = makeProvider({ id: 'a', title: 'old' });
    const p2 = makeProvider({ id: 'a', title: 'new' });
    useViewStore.getState().register(p1);
    useViewStore.getState().register(p2);
    expect(useViewStore.getState().providers).toHaveLength(1);
    expect(useViewStore.getState().providers[0].title).toBe('new');
  });
});

describe('byMount', () => {
  it('filters by mount and sorts by order', () => {
    const providers: ViewProvider[] = [
      makeProvider({ id: 'a', mount: 'sidebar', order: 30 }),
      makeProvider({ id: 'b', mount: 'center', order: 10 }),
      makeProvider({ id: 'c', mount: 'sidebar', order: 10 }),
    ];
    const result = byMount(providers, 'sidebar');
    expect(result.map((p) => p.id)).toEqual(['c', 'a']);
  });

  it('returns empty for no matches', () => {
    const providers: ViewProvider[] = [
      makeProvider({ id: 'a', mount: 'sidebar', order: 10 }),
    ];
    expect(byMount(providers, 'center')).toEqual([]);
  });
});

describe('byNavGroup', () => {
  it('filters by navGroup and sorts by order', () => {
    const providers: ViewProvider[] = [
      makeProvider({ id: 'a', navGroup: 'top', order: 20 }),
      makeProvider({ id: 'b', navGroup: 'bottom', order: 10 }),
      makeProvider({ id: 'c', navGroup: 'top', order: 5 }),
    ];
    const result = byNavGroup(providers, 'top');
    expect(result.map((p) => p.id)).toEqual(['c', 'a']);
  });

  it('excludes providers without navGroup', () => {
    const providers: ViewProvider[] = [
      makeProvider({ id: 'a', order: 10 }),
      makeProvider({ id: 'b', navGroup: 'top', order: 10 }),
    ];
    expect(byNavGroup(providers, 'top')).toHaveLength(1);
  });
});
