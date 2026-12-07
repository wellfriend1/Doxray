import * as React from "react";
import { StudioLink } from "@/components/document-editor/pdf-studio/host";

/**
 * Stands in for `next/link` inside the package: the UI kit of the Wellfriend website links with `next/link`, and
 * the SDK package routes every anchor through the host (`StudioHost.Link`) instead.
 */
type Props = Omit<React.AnchorHTMLAttributes<HTMLAnchorElement>, "href"> & {
  href: string | { pathname?: string | null };
  prefetch?: boolean | null;
  scroll?: boolean;
  replace?: boolean;
  shallow?: boolean;
  passHref?: boolean;
  legacyBehavior?: boolean;
};

const Link = React.forwardRef<HTMLAnchorElement, Props>(function Link(
  { href, prefetch: _prefetch, scroll: _scroll, replace: _replace, shallow: _shallow, passHref: _passHref, legacyBehavior: _legacy, ...rest },
  ref,
) {
  return <StudioLink ref={ref} href={typeof href === "string" ? href : href.pathname ?? "#"} {...rest} />;
});

export default Link;
