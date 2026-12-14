import { useSyncExternalStore } from "react";

// The URL is the navigation state.
const subscribe = (cb: () => void) => {
  window.addEventListener("popstate", cb);
  window.addEventListener("navigate", cb);
  return () => {
    window.removeEventListener("popstate", cb);
    window.removeEventListener("navigate", cb);
  };
};

export const usePath = () => useSyncExternalStore(subscribe, () => window.location.pathname);

export const useSearch = () => useSyncExternalStore(subscribe, () => window.location.search);

export function navigate(to: string, { scroll = true } = {}) {
  window.history.pushState(null, "", to);
  window.dispatchEvent(new Event("navigate"));
  if (scroll) window.scrollTo(0, 0);
}
