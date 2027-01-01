import { useEffect, useRef, useState } from 'react';
import { PluginWebSession, type WebComponentProps } from './PluginWebPage';

/** 只接收定义方的静态页面和已校验的显式参数。修订、授权和选择随上层组件实例失效。 */
export function PluginWebComponent(props: WebComponentProps) {
  const host = useRef<HTMLDivElement>(null);
  const [started, setStarted] = useState(() => typeof IntersectionObserver === 'undefined');
  const [attempt, setAttempt] = useState(0);
  const denied = !!props.web.actions?.length;

  // 长列表中只为临近可视区的组件启动 iframe 和独立解释器。滚出后保留本次的编辑与脚本状态。
  useEffect(() => {
    if (denied || started || !host.current) return;
    const observer = new IntersectionObserver(entries => {
      if (entries.some(entry => entry.isIntersecting)) setStarted(true);
    }, { rootMargin: '160px 0px' });
    observer.observe(host.current);
    return () => observer.disconnect();
  }, [started, denied]);

  if (denied) return <div role="alert" className="text-meta text-fg-secondary">组件不能调用插件操作。</div>;
  return (
    <div ref={host} className="min-h-9 w-full min-w-0">
      {started && <PluginWebSession key={attempt} component={props} retry={() => setAttempt(n => n + 1)} />}
    </div>
  );
}
