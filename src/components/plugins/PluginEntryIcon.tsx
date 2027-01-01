import {
  BookOpen, Bot, Brain, ChartColumn, Clock, Cloud, Code, FileText, Folder, Globe, Image,
  LayoutGrid, MessageSquare, Palette, Puzzle, Search, Sparkles, SquareTerminal, Wrench,
  Zap, type LucideIcon,
} from 'lucide-react';
import type { UiIcon, UiRegistration } from '@/lib/pluginUi';

const icons: Record<UiIcon, LucideIcon> = {
  puzzle: Puzzle, terminal: SquareTerminal, folder: Folder, file: FileText, code: Code,
  chart: ChartColumn, grid: LayoutGrid, image: Image, palette: Palette, wrench: Wrench,
  search: Search, chat: MessageSquare, brain: Brain, bot: Bot, sparkles: Sparkles,
  book: BookOpen, clock: Clock, cloud: Cloud, globe: Globe, zap: Zap,
};

/** 只渲染宿主打包的图标。多入口的总按钮仍使用插件图标。 */
export function PluginEntryIcon({ entry, size = 16, className }: {
  entry?: UiRegistration | null;
  size?: number;
  className?: string;
}) {
  const name = entry?.contribution.icon;
  const Icon = name && Object.prototype.hasOwnProperty.call(icons, name) ? icons[name] : Puzzle;
  return <Icon size={size} aria-hidden className={className} />;
}
