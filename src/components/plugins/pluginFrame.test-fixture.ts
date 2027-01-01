import { vi } from 'vitest';

/** jsdom 不执行 srcdoc 导航。只把宿主设置的 CSP 头放进模拟子文档，不添加插件内容。 */
export function mockPluginFrameDocument() {
  const get = Object.getOwnPropertyDescriptor(HTMLIFrameElement.prototype, 'contentDocument')!.get!;
  return vi.spyOn(HTMLIFrameElement.prototype, 'contentDocument', 'get').mockImplementation(function (this: HTMLIFrameElement) {
    const child: Document | null = get.call(this);
    if (child && !child.head.querySelector('meta[http-equiv]')) {
      const meta = child.createElement('meta');
      meta.httpEquiv = 'Content-Security-Policy';
      meta.content = /http-equiv="Content-Security-Policy" content="([^"]+)"/.exec(this.srcdoc)?.[1] ?? '';
      child.head.appendChild(meta);
    }
    return child;
  });
}
