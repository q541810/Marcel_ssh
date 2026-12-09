/**
 * 本机已安装字体的枚举（界面字体选择器用）。
 *
 * 为什么走后端而不是 `navigator.queryLocalFonts()`：后者要 LocalFonts 权限，Tauri 要到
 * 2.12 才暴露处理它的 API（本仓库锁的是 2.10.3），而且 macOS / Linux / Android 的平台后端
 * 都还不支持这个权限。后端命令 `list_system_font_families` 用 fontdb 扫系统字体目录、读字体
 * 文件的 name table，拿到的直接是 CSS 能用的家族名（注册表值名那种 `Xxx Bold (TrueType)`
 * 不需要再清洗）。
 *
 * Android 上装不了自定义字体，命令恒返回空列表 —— 界面字体在手机上只有「跟随系统」。
 */
import { invoke } from '@tauri-apps/api/core';

let cached: Promise<string[]> | null = null;

/** 去空、去重（CSS 字体名大小写不敏感）、按本地化排序（中文按拼音）。 */
export function normalizeFontFamilies(
  names: readonly string[] | null | undefined,
): string[] {
  if (!names) return [];
  const seen = new Set<string>();
  const result: string[] = [];
  for (const raw of names) {
    const name = (raw ?? '').trim();
    if (!name) continue;
    const key = name.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    result.push(name);
  }
  return result.sort((a, b) => a.localeCompare(b, 'zh-Hans-CN'));
}

/**
 * 本机字体家族名列表（已去重排序）。结果缓存在内存里：枚举要扫整个字体目录，
 * 每次打开选择器都重扫会卡一下。用户装完新字体重启应用即可看到。
 */
export function listSystemFontFamilies(): Promise<string[]> {
  if (!cached) {
    cached = invoke<string[]>('list_system_font_families')
      .then(normalizeFontFamilies)
      .catch((err) => {
        console.warn('[systemFonts] 枚举本机字体失败:', err);
        // 失败不缓存：下次打开选择器再试一次（后端命令异常不该让列表永远空着）。
        cached = null;
        return [];
      });
  }
  return cached;
}

/** 丢掉枚举缓存（单测用；也是「重新扫描」按钮将来要调的口子）。 */
export function resetSystemFontFamiliesCache(): void {
  cached = null;
}
