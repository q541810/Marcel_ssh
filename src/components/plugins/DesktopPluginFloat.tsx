import Modal from '@/components/ui/Modal';
import { PluginFloatLauncher } from './PluginFloatLauncher';

export default function DesktopPluginFloat() {
  return <PluginFloatLauncher mobile={false} Panel={Modal} />;
}
