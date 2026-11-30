"use client";

import { useCallback, useSyncExternalStore } from "react";

/**
 * SSR-safe media query hook.
 *
 * useSyncExternalStore rather than useState + useEffect so the first client
 * render already knows the answer — the effect version paints the desktop
 * layout for a frame on a phone, which is a visible flash of the wrong UI.
 * The server snapshot is always `false`, so mobile-only branches must be the
 * additive ones (a drawer that starts closed, not a layout that starts split).
 */
export function useMediaQuery(query: string): boolean {
  const subscribe = useCallback(
    (onChange: () => void) => {
      const mql = window.matchMedia(query);
      mql.addEventListener("change", onChange);
      return () => mql.removeEventListener("change", onChange);
    },
    [query]
  );

  return useSyncExternalStore(
    subscribe,
    () => window.matchMedia(query).matches,
    () => false
  );
}

/** Tailwind's `md` breakpoint: below it, the split-pane layouts stack. */
export const useIsMobile = () => useMediaQuery("(max-width: 767px)");
