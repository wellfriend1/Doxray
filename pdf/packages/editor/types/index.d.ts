import type * as React from "react";

export type StudioLinkProps = Omit<React.AnchorHTMLAttributes<HTMLAnchorElement>, "href"> & { href: string };
export type StudioRouter = Readonly<{ push(href: string): void; replace(href: string): void; refresh(): void }>;
export type StudioPaths = Readonly<{ document(documentId: string): string; editor(documentId: string): string }>;
/** Everything the editor needs from your site. With no provider it uses `fetch`, `<a>` and `window.location`. */
export type StudioHost = Readonly<{
  request(input: RequestInfo | URL, init?: RequestInit): Promise<Response>;
  Link: React.ForwardRefExoticComponent<StudioLinkProps & React.RefAttributes<HTMLAnchorElement>>;
  router: StudioRouter;
  paths: StudioPaths;
}>;

/** A PDF from the person's own browser: edits stay local, download works, Save and Share send them to `signInHref`. */
export type LocalEditorSource = { file: File; signInHref: string; signUpHref: string; backHref: string };

export type PdfStudioProps = {
  /** The saved document's id (empty string for a local file). */
  documentId: string;
  versionId: string;
  versionNumber: number;
  /** The document title; also the download name. */
  title: string;
  local?: LocalEditorSource | null;
};

export declare function PdfStudio(props: PdfStudioProps): React.JSX.Element;
export declare const PdfStudioEditor: typeof PdfStudio;
export declare function StudioHostProvider(props: { host: StudioHost; children: React.ReactNode }): React.JSX.Element;
export declare const StudioLink: React.ForwardRefExoticComponent<StudioLinkProps & React.RefAttributes<HTMLAnchorElement>>;
export declare const plainStudioHost: StudioHost;
export declare function studioRequest(input: RequestInfo | URL, init?: RequestInit): Promise<Response>;
export declare function useStudioHost(): StudioHost;
export declare function PdfStudioStructureDialog(props: Record<string, unknown>): React.JSX.Element | null;
