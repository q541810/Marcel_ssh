import { create } from 'zustand';
import type { UiRegistration } from '@/lib/pluginUi';
import { uiToken } from '@/lib/pluginUiRegistry';
import { CUSTOM_PRESET_ID, DEFAULT_UI_THEME_ZONES, deriveNeutralRamp, deriveTerminalColors, getUiThemePreset, inferScheme } from '@/lib/uiTheme';
import type { TerminalColors, UiThemeSettings } from '@/lib/types';

/** 本机记住具体入口与修订。配色只取当前授权快照，不写入设置或同步流。 */
const key = 'marcel.plugin.theme';
interface ActiveTheme {
  token: string;
  uiTheme: UiThemeSettings;
  terminalColors: TerminalColors;
}
const useStore = create<{ active?: ActiveTheme }>(() => ({}));
let available = new Map<string, UiRegistration>();
let selected: string | null | undefined;

function remember(token: string | null) {
  selected = token;
  try {
    if (token) localStorage.setItem(key, token);
    else localStorage.removeItem(key);
  } catch {
    // 存储受限时，本次运行中仍能手动选择和恢复。
  }
}

export function pluginThemeColors(entry: UiRegistration) {
  const raw = entry.contribution.theme;
  if (entry.contribution.slot !== 'app.theme' || !raw) return;
  const { bg, card, textHeading, accent } = raw;
  if (![bg, card, textHeading, accent].every((v) => typeof v === 'string' && /^#[0-9a-f]{6}$/i.test(v))) return;
  const anchors = { bg, card, textHeading, accent };
  const light = inferScheme({ ...DEFAULT_UI_THEME_ZONES, ...anchors }) === 'light';
  const base = light ? getUiThemePreset('daylight')?.zones : undefined;
  return deriveNeutralRamp({ ...(base ?? DEFAULT_UI_THEME_ZONES), ...anchors });
}

function apply(token?: string | null): boolean {
  const previous = useStore.getState().active;
  if (previous?.token === token && token && available.has(token)) return true;
  const entry = token && available.get(token);
  const zones = entry && pluginThemeColors(entry);
  if (token && zones) {
    useStore.setState({ active: {
      token, uiTheme: { presetId: CUSTOM_PRESET_ID, zones }, terminalColors: deriveTerminalColors(zones),
    } });
    return true;
  }
  if (previous) useStore.setState({ active: undefined });
  return !token;
}

/** 成功快照中已无原修订即撤销。暂时读不到快照只停止应用，成功重读后复核。 */
export function syncPluginThemes(entries?: readonly UiRegistration[]) {
  available = new Map(entries?.map((entry) => [uiToken(entry), entry]));
  if (!entries) {
    apply();
    selected = undefined;
    return;
  }
  if (selected === undefined) {
    try { selected = localStorage.getItem(key); }
    catch { selected = null; }
  }
  if (!apply(selected)) remember(null);
}

/** 过期点击不应覆盖用户刚选的新主题。 */
export function choosePluginTheme(token?: string) {
  if (token && !available.has(token)) return;
  if (apply(token)) remember(token ?? null);
}

export const usePluginTheme = () => useStore((s) => s.active);
export const currentPluginTheme = () => useStore.getState().active;
