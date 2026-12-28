import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { resolve } from "path";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);

/** 取模块所属包名；pnpm 的路径里有 `.pnpm/<包>@<版本>/node_modules/` 前缀，从后往前找。 */
function packageName(id: string): string | null {
  const marker = "node_modules/";
  const file = id.replace(/\\/g, "/");
  const at = file.lastIndexOf(marker);
  if (at === -1) return null;
  const rest = file.slice(at + marker.length);
  if (rest.startsWith("@")) {
    const [scope, name] = rest.split("/");
    return name ? `${scope}/${name}` : null;
  }
  return rest.split("/")[0] || null;
}

/**
 * 把体积大的依赖按能力拆成独立 chunk：它们几乎每个页面都用，留在自动分块里会跟
 * 各平台的 App 代码挤成一块，一处改动让整块失效，启动时还要一次解析上兆脚本。
 *
 * 两条边界：
 * - 只收「大 + 到处都在用」的库。懒加载才用得上的包（如 `@codemirror/lang-*` 语言包、
 *   `@xterm/addon-canvas`、`@xterm/addon-serialize`）故意不列，并进启动包是无谓开销。
 * - 按包名前缀归组，以后加同族依赖自动落位；顺序有意义——math / highlight 要先于下面的
 *   remark-* / rehype-* 前缀规则，否则会把 katex、highlight.js 拆进 markdown。
 */
const VENDOR_CHUNKS: Array<[RegExp, string]> = [
  [/^(react|react-dom|scheduler)$/, "react"],
  [/^@xterm\/(xterm|addon-fit|addon-web-links|addon-webgl)$/, "xterm"],
  [/^(katex|rehype-katex|remark-math)$/, "math"],
  [/^(highlight\.js|lowlight|rehype-highlight)$/, "highlight"],
  [/^@codemirror\/(view|state|commands|language|search|theme-one-dark|legacy-modes)$/, "codemirror"],
  [/^@lezer\/(common|highlight|lr)$/, "codemirror"],
  [/^(react-markdown|unified|trough|bail|devlop|zwitch|is-plain-obj|github-slugger)$/, "markdown"],
  [
    /^(remark|rehype|micromark|mdast|hast|unist|vfile|character-entities|parse-entities|decode-named-character-reference|property-information|space-separated-tokens|comma-separated-tokens|markdown-table|html-url-attributes|style-to-object|inline-style-parser|trim-lines|longest-streak|ccount|escape-string-regexp)([-/].*)?$/,
    "markdown",
  ],
];

function manualChunks(id: string): string | undefined {
  const pkg = packageName(id);
  if (!pkg) return undefined;
  for (const [pattern, chunk] of VENDOR_CHUNKS) {
    if (pattern.test(pkg)) return chunk;
  }
  return undefined;
}

// 编译期固定原生正式包的界面。开发、浏览器预览和未知平台仍支持运行时切换。
const target = process.env.TAURI_ENV_PLATFORM ?? process.env.TAURI_PLATFORM;
const nativeUi = target === "windows" ? "desktop" : target === "android" ? "mobile" : null;

// https://v2.tauri.app/start/frontend/vite/
export default defineConfig(({ command, mode }) => ({
  optimizeDeps: {
    entries: ["index.html"],
  },
  define: {
    "import.meta.env.MARCEL_BUNDLED_PLATFORM": JSON.stringify(
      command === "build" && mode === "production" && !process.env.TAURI_DEBUG ? nativeUi : null,
    ),
  },
  plugins: [
    react(),
    tailwindcss(),
    {
      name: "katex-woff2",
      enforce: "pre",
      apply: "build",
      transform(css, id) {
        // 两端 WebView 均支持 WOFF2。在 Vite 收集 URL 前去掉同一字形的旧格式。
        if (!id.endsWith("/katex/dist/katex.min.css")) return;
        return css.replace(/(src:\s*url\([^)]+\.woff2\)\s*format\("woff2"\))\s*,[^;}]+/g, "$1");
      },
    },
  ],

  resolve: {
    alias: {
      "@": resolve(__dirname, "./src"),
      // Its browser entry calls document.createElement, which cannot run in a Worker.
      // The package's default entry uses the same entity table without a DOM.
      "decode-named-character-reference": require.resolve("decode-named-character-reference"),
      // KaTeX's HAST adapter also has a DOM-only browser entry (DOMParser).
      "hast-util-from-html-isomorphic": require.resolve("hast-util-from-html-isomorphic"),
    },
  },

  // Prevent Vite from clearing the terminal so Tauri logs remain visible
  clearScreen: false,

  server: {
    port: 1420,
    strictPort: true,
    // Tauri dev server expects the frontend on localhost
    host: false,
    // Optimize dev server performance
    hmr: {
      overlay: false,
    },
    watch: {
      // scratch 里有整份临时工作树和 HTML 预览。只排除本项目的临时目录，
      // 既避免启动时遍历，也避免保存预览时把正在调试的窗口整页刷新。
      ignored: ["**/node_modules/**", "**/src-tauri/**", resolve(__dirname, "scratch/**")],
    },
  },

  // Default Vite is only VITE_; Tauri needs TAURI_* too. Both required —
  // otherwise VITE_FORCE_PLATFORM from .env.mobile never reaches the client.
  envPrefix: ["VITE_", "TAURI_"],

  build: {
    // Tauri uses Chromium on Windows/Linux and WebKit on macOS
    target: target === "windows" ? "chrome105" : "safari14",
    // Produce sourcemaps for debug builds
    sourcemap: !!process.env.TAURI_DEBUG,
    // Minify for production
    minify: !process.env.TAURI_DEBUG ? "esbuild" : false,
    // markdown worker（约 820 kB）要在 worker 里自带
    // unified + KaTeX + highlight.js 整条解析链，而且必须打成 iife —— module worker
    // 在旧 WKWebView（Safari 14）不能跑，降级成主线程同步解析会卡对话列表。
    // 它按需加载、不占主线程。保留体积告警，单平台构建不再自动拆分双端共用的代码。
    chunkSizeWarningLimit: 900,
    rollupOptions: {
      output: {
        // 按依赖拆包，别退回「一个大 vendor 块」：规则见文件顶部的 VENDOR_CHUNKS
        manualChunks,
      },
    },
  },
}));
