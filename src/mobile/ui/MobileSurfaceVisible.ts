import { createContext } from 'react';

// Portals leave their parent's DOM. Keep a parked editor mounted, but suspend
// its portal and Android back gesture together with its owning tab.
export const MobileSurfaceVisible = createContext(true);
