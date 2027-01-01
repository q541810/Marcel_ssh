import { useSyncExternalStore } from 'react';
import { parseAppError } from '@/lib/errors';
import { readPluginStore, subscribePluginChanges, subscribePluginStores } from '@/lib/localPlugins';
import { uiStoreKeys, type UiRegistration } from '@/lib/pluginUi';
import { uiToken, type UiRegistry } from '@/lib/pluginUiRegistry';

type Result = Awaited<ReturnType<typeof readPluginStore>>;
type Snapshot =
  | { status: 'loading' }
  | { status: 'error'; message: string }
  | { status: 'ready'; result: Result };

const loading: Snapshot = { status: 'loading' };
const denied: Snapshot = { status: 'error', message: '未授权' };

function failure(error: unknown): Snapshot {
  const { kind } = parseAppError(error);
  return { status: 'error', message: kind === 'PluginConflict'
    ? '插件已更改，请重新打开' : '状态不可用，请检查插件授权和连接' };
}

interface Reader {
  subscribe: (listener: () => void) => () => void;
  read: () => Snapshot;
  retry: () => void;
}

interface Active {
  refresh: (clear: boolean) => void;
  fail: (error: unknown) => void;
}

interface Watch {
  stopChanges: () => void;
  stopStores?: () => void;
}

/** 一个窗口的注册快照只在显示状态时订阅一次。通知不带数据，每个入口按原修订重新核权。 */
function createReaders() {
  const readers = new Map<string, Reader>();
  const active = new Set<Active>();
  let watch: Watch | undefined;

  function close() {
    const previous = watch;
    watch = undefined;
    previous?.stopChanges();
    previous?.stopStores?.();
  }

  function start() {
    if (watch) return;
    // 授权、插件或依赖变化时先隐藏旧值。普通更新等待本机重读，避免无关图表闪烁、
    // 手机抽屉关闭，或频繁刷新使表格一直回到第一页。
    const ticket: Watch = {
      stopChanges: subscribePluginChanges(() => {
        if (watch === ticket) active.forEach((item) => item.refresh(true));
      }),
    };
    watch = ticket;
    active.forEach((item) => item.refresh(true));
    void subscribePluginStores(() => {
      if (watch === ticket) active.forEach((item) => item.refresh(false));
    }).then((stop) => {
      if (watch !== ticket) { stop(); return; }
      watch.stopStores = stop;
      // 先监听再读取，避免在第一次读取与异步订阅就绪之间漏掉写入。
      active.forEach((item) => item.refresh(true));
    }).catch((error: unknown) => {
      if (watch !== ticket) return;
      close();
      active.forEach((item) => item.fail(error));
    });
  }

  function bind(entry: UiRegistration, name: string): Reader {
    const listeners = new Set<() => void>();
    let state: Snapshot = loading;
    // 普通通知只安排新读取。以实际发出并已接纳的最新回复为界，避免通知快于
    // 读取时每次都废弃尚未完成的结果。授权变化和卸载立即挡住所有在途请求。
    let issued = 0;
    let accepted = 0;
    let queued = false;
    const pending = new Set<number>();
    let followUp = false;
    function invalidate() {
      accepted = issued;
      pending.clear();
      followUp = false;
    }
    function publish(next: Snapshot) {
      if (state === next) return;
      state = next;
      listeners.forEach((listener) => listener());
    }
    const item: Active = {
      refresh(clear) {
        if (!listeners.size) return;
        if (clear) {
          invalidate();
          publish(loading);
        }
        if (queued || !watch?.stopStores) return;
        // 让一次新读取能越过迟到的旧请求。持续写入时把更多通知合为一次补读，
        // 不在手机上积压无效请求。撤权与新挂载不等待旧请求。
        if (pending.size >= 2) { followUp = true; return; }
        followUp = false;
        queued = true;
        queueMicrotask(async () => {
          queued = false;
          if (!listeners.size || !watch?.stopStores) return;
          const request = ++issued;
          pending.add(request);
          try {
            const result = await readPluginStore(entry, name);
            if (request <= accepted) return;
            accepted = request;
            if (result.key !== name) { publish(denied); return; }
            if (state.status === 'ready' && state.result.version === result.version &&
                state.result.exists === result.exists) return;
            publish({ status: 'ready', result });
          } catch (error) {
            if (request > accepted) {
              accepted = request;
              publish(failure(error));
            }
          } finally {
            if (pending.delete(request) && followUp) item.refresh(false);
          }
        });
      },
      fail(error) {
        invalidate();
        publish(failure(error));
      },
    };
    return {
      read: () => state,
      subscribe(listener) {
        listeners.add(listener);
        if (listeners.size === 1) {
          active.add(item);
          if (!watch) start();
          else item.refresh(true);
        }
        return () => {
          listeners.delete(listener);
          if (listeners.size) return;
          active.delete(item);
          invalidate();
          state = loading;
          // 一次 React 提交内先卸载再挂载不需要重复向后端登记。
          if (!active.size) queueMicrotask(() => { if (!active.size) close(); });
        };
      },
      retry() {
        if (!listeners.size) return;
        if (!watch) start();
        else item.refresh(true);
      },
    };
  }

  return (entry: UiRegistration, name: string) => {
    const key = uiToken(entry) + ':' + name;
    let reader = readers.get(key);
    if (!reader && uiStoreKeys(entry.contribution).includes(name)) {
      reader = bind(entry, name);
      readers.set(key, reader);
    }
    return reader;
  };
}

const registries = new WeakMap<UiRegistry, ReturnType<typeof createReaders>>();
const idle = () => () => {};
const unavailable = () => denied;

export function usePluginStore(registry: UiRegistry, entry: UiRegistration | undefined, name: string) {
  const current = entry && registry.byToken.get(uiToken(entry));
  let reader: Reader | undefined;
  if (current && name) {
    let readers = registries.get(registry);
    if (!readers) {
      readers = createReaders();
      registries.set(registry, readers);
    }
    reader = readers(current, name);
  }
  const state = useSyncExternalStore(reader?.subscribe ?? idle, reader?.read ?? unavailable, unavailable);
  return { state, retry: reader?.retry };
}
