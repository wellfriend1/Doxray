"use client";

import * as React from "react";

/**
 * QF-9331: the one seam between PDF Studio and the website that hosts it. Studio reaches the network, navigation and
 * links only through this file, so the editor can ship inside the wellfriendpdf SDK and run on any site: the host
 * supplies how requests are authenticated, how links and navigation behave (Next.js, a router, a plain page), and where
 * its documents live. Nothing here imports the main app (`@/...`) or `next/*`.
 *
 * - `request`: a same-origin or absolute API call with the host's credentials (the main app: its browser transport).
 * - `Link`: an anchor the host's router can intercept (the main app: `next/link`).
 * - `router`: client navigation (the main app: the App Router).
 * - `paths`: where the host's pages for a document live.
 *
 * With no provider the defaults are a plain `fetch`, a plain `<a>` and `window.location`, so the editor still works.
 */
import { plainStudioHost, releaseActiveStudioHost, setActiveStudioHost, type StudioHost, type StudioLinkProps } from "./host-core";

export { plainStudioHost, studioRequest } from "./host-core";
export type { StudioHost, StudioLinkProps, StudioPaths, StudioRouter } from "./host-core";

const StudioHostContext = React.createContext<StudioHost>(plainStudioHost);

export function StudioHostProvider({ host, children }: { host: StudioHost; children: React.ReactNode }) {
  setActiveStudioHost(host);
  React.useEffect(() => {
    setActiveStudioHost(host);
    return () => releaseActiveStudioHost(host);
  }, [host]);
  return <StudioHostContext.Provider value={host}>{children}</StudioHostContext.Provider>;
}

export function useStudioHost(): StudioHost {
  return React.useContext(StudioHostContext);
}

/** An anchor routed by the host. */
export const StudioLink = React.forwardRef<HTMLAnchorElement, StudioLinkProps>(function StudioLink(props, ref) {
  const { Link } = useStudioHost();
  return <Link ref={ref} {...props} />;
});
