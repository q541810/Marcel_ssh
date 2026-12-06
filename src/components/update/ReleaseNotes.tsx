import { createContext, type ComponentPropsWithoutRef } from 'react';
import Markdown, { defaultUrlTransform, type Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { RELEASES_URL, openExternalLink } from '@/lib/externalLinks';

interface ReleaseNotesProps {
  /** 更新清单里的更新说明（Markdown 原文）。没有说明时什么都不渲染，界面与从前一致。 */
  notes?: string | null;
  /** 这份说明属于哪个版本。 */
  version: string;
  /**
   * 用在高度固定的浮层里（标题栏药丸的气泡）：内容区限高并在内部滚动，
   * 下面的按钮始终露在外面。页面里（设置页、手机浮层）交给外层滚动，不套内层滚动条。
   */
  scrollable?: boolean;
  /** 外层间距等附加样式，由摆放它的界面决定。 */
  className?: string;
}

type BlockProps = ComponentPropsWithoutRef<'p'> & { node?: unknown };

/** 当前这段 code 是否处在代码块（pre）里：两种 code 的外观不同。 */
const InCodeBlockContext = createContext(false);

/** 各级标题在说明里是分节用的，按「节标题 / 分类标题」两档收，不照搬网页字号。 */
function SectionTitle({ node: _node, className, ...props }: BlockProps) {
  return <p className={className} {...props} />;
}

function ExternalLink({
  node: _node,
  href,
  children,
}: ComponentPropsWithoutRef<'a'> & { node?: unknown }) {
  return (
    <a
      href={href}
      className="rounded-sm text-indigo-300 underline decoration-indigo-300/40 underline-offset-2 hover:decoration-indigo-300 focus-ring pressable"
      onClick={(event) => {
        event.preventDefault();
        if (href) openExternalLink(href);
      }}
    >
      {children}
    </a>
  );
}

/**
 * 只做排版映射，不做任何富交互。两条安全前提来自 react-markdown 的默认行为，这里刻意
 * 不放开：说明里的网页代码按文字显示（不接 rehype-raw）；链接地址先过协议过滤。更新说明
 * 经第三方镜像分发、不在安装包签名的保护范围内，所以它在这里永远只是「给人看的文字」。
 *
 * 不复用聊天消息的 `MarkdownBody`：它会把长得像服务器路径的代码变成可点的文件芯片，
 * 更新说明里的路径点了只会指向一台没连接的服务器。
 */
const components: Components = {
  h1: (props) => (
    <SectionTitle {...props} className="mb-1 mt-4 text-body font-semibold text-fg first:mt-0" />
  ),
  h2: (props) => (
    <SectionTitle {...props} className="mb-1 mt-4 text-body font-semibold text-fg first:mt-0" />
  ),
  h3: (props) => (
    <SectionTitle {...props} className="mb-1 mt-3 text-meta font-medium text-fg first:mt-0" />
  ),
  h4: (props) => (
    <SectionTitle {...props} className="mb-1 mt-3 text-meta font-medium text-fg first:mt-0" />
  ),
  h5: (props) => (
    <SectionTitle {...props} className="mb-1 mt-3 text-meta font-medium text-fg first:mt-0" />
  ),
  h6: (props) => (
    <SectionTitle {...props} className="mb-1 mt-3 text-meta font-medium text-fg first:mt-0" />
  ),
  p: (props) => (
    <p {...props} className="my-1.5 text-body leading-relaxed text-fg-secondary first:mt-0 last:mb-0" />
  ),
  ul: (props) => (
    <ul {...props} className="my-1.5 flex list-disc flex-col gap-1 pl-4 first:mt-0 last:mb-0" />
  ),
  ol: (props) => (
    <ol {...props} className="my-1.5 flex list-decimal flex-col gap-1 pl-4 first:mt-0 last:mb-0" />
  ),
  li: (props) => (
    <li {...props} className="text-body leading-relaxed text-fg-secondary [&_ul]:mt-1 [&_ol]:mt-1" />
  ),
  strong: (props) => <strong {...props} className="font-medium text-fg" />,
  pre: ({ node: _node, ...props }) => (
    <InCodeBlockContext.Provider value>
      <pre
        {...props}
        className="my-2 overflow-x-auto rounded-lg bg-fill-soft p-2.5 font-mono text-caption leading-relaxed text-fg"
      />
    </InCodeBlockContext.Provider>
  ),
  code: ({ node: _node, className, ...props }) => (
    // 代码块里的 code 不再套行内代码的底色（外层 pre 已经有块底色）
    <InCodeBlockContext.Consumer>
      {(inBlock) => (
        <code
          {...props}
          className={
            inBlock
              ? `font-mono text-caption text-fg ${className ?? ''}`
              : // 很长的行内代码（一串路径）要在气泡里换行，不能向右撑出去
                `rounded-sm bg-fill-soft px-1 py-0.5 font-mono text-caption text-fg break-words ${className ?? ''}`
          }
        />
      )}
    </InCodeBlockContext.Consumer>
  ),
  a: ExternalLink,
  hr: (props) => <hr {...props} className="my-3 border-edge-subtle" />,
  blockquote: (props) => (
    <blockquote
      {...props}
      className="my-1.5 border-l-2 border-edge pl-3 text-body leading-relaxed text-fg-tertiary"
    />
  ),
  img: ({ node: _node, ...props }) => <img {...props} className="my-1.5 max-w-full rounded-lg" alt={props.alt ?? ''} />,
  table: (props) => (
    // 表格可能比气泡宽：在它自己这一层横向滚动，不撑宽外面的内容区
    <div className="my-1.5 overflow-x-auto">
      <table {...props} className="w-full border-collapse text-body text-fg-secondary" />
    </div>
  ),
  th: (props) => (
    <th {...props} className="border-b border-edge px-2 py-1 text-left font-medium text-fg" />
  ),
  td: (props) => <td {...props} className="px-2 py-1 align-top" />,
};

/**
 * 「更新内容」块：桌面药丸气泡、手机更新浮层、两端设置页共用同一份排版。
 *
 * 固定带一行提示：这里只是最新一版的改动。跨多个版本升级的人看不到中间几版，
 * 得让他知道完整的更新记录在发布页，而不是以为「这次更新就只有这些」。
 */
export default function ReleaseNotes({
  notes,
  version,
  scrollable = false,
  className,
}: ReleaseNotesProps) {
  const text = notes?.trim();
  if (!text) return null;

  return (
    <section
      aria-label={`v${version} 的更新内容`}
      className={`min-w-0 ${className ?? ''}`}
      data-release-notes
    >
      <div className="mb-1.5 flex items-baseline gap-2">
        <span className="text-meta font-medium text-fg">更新内容</span>
        <span className="font-mono text-caption text-fg-tertiary">v{version}</span>
      </div>
      <div
        className={`break-words ${
          scrollable ? 'max-h-[40vh] overflow-y-auto overscroll-contain pr-1' : ''
        }`}
        data-release-notes-body
      >
        <Markdown remarkPlugins={[remarkGfm]} components={components} urlTransform={defaultUrlTransform}>
          {text}
        </Markdown>
      </div>
      {/* 底部留白：链接的点按区向外撑到 44px，不留白会盖住紧贴在下面的操作按钮 */}
      <p className="mt-2 pb-2 text-caption leading-relaxed text-fg-tertiary">
        只显示最新一版的更新内容；跨多个版本升级时，更早版本的改动请到
        <button
          type="button"
          onClick={() => openExternalLink(RELEASES_URL)}
          className="rounded-sm text-caption text-indigo-300 underline decoration-indigo-300/40 underline-offset-2 hover:decoration-indigo-300 pressable focus-ring hit-area"
        >
          发布页
        </button>
        查看。
      </p>
    </section>
  );
}
