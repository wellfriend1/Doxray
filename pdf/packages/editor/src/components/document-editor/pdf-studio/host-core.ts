import * as React from "react";

/**
 * QF-9331: the neutral half of the PDF Studio host seam: the host types, the plain browser defaults and the active
 * host that module-level helpers (the signing, share, save and structure calls) read. It has no JSX and no
 * "use client", so server-neutral `.ts` modules may import it; `host.tsx` adds the React context, provider and link.
 * Nothing here imports the main app (`@/...`) or `next/*`.
 */
export type StudioLinkProps = Omit<React.AnchorHTMLAttributes<HTMLAnchorElement>, "href"> & { href: string };

export type StudioRouter = Readonly<{
  push: (href: string) => void;
  replace: (href: string) => void;
  refresh: () => void;
}>;

export type StudioPaths = Readonly<{
  /** The document's own page (Back to document, versions, viewer). */
  document: (documentId: string) => string;
  /** The editor route of a document (reopening on a saved version). */
  editor: (documentId: string) => string;
}>;

export type StudioHost = Readonly<{
  request: (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>;
  Link: React.ForwardRefExoticComponent<StudioLinkProps & React.RefAttributes<HTMLAnchorElement>>;
  router: StudioRouter;
  paths: StudioPaths;
}>;

const PlainLink = React.forwardRef<HTMLAnchorElement, StudioLinkProps>(function PlainLink(props, ref) {
  return React.createElement("a", { ref, ...props });
});

/** A plain `fetch` for hosts that give no request function (the defaults are the browser's own). */
const plainRequest: StudioHost["request"] = (input, init) => globalThis.fetch(input, init);

export const plainStudioHost: StudioHost = {
  request: plainRequest,
  Link: PlainLink,
  router: {
    push: (href) => window.location.assign(href),
    replace: (href) => window.location.replace(href),
    refresh: () => window.location.reload(),
  },
  paths: {
    document: (id) => `/dashboard/documents/${encodeURIComponent(id)}`,
    editor: (id) => `/dashboard/documents/${encodeURIComponent(id)}/edit`,
  },
};

/** The provider's host, for module-level helpers that run outside React (set while a provider is mounted). */
let active: StudioHost = plainStudioHost;

export function setActiveStudioHost(host: StudioHost) {
  active = host;
}

/** Back to the plain defaults when `host` is still the active one (a provider unmounting). */
export function releaseActiveStudioHost(host: StudioHost) {
  if (active === host) active = plainStudioHost;
}

/** The host's request function, for code that is not a component (the signing, share, save and structure calls). */
export function studioRequest(input: RequestInfo | URL, init?: RequestInit) {
  return active.request(input, init);
}
