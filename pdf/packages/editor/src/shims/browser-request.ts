import { studioRequest } from "@/components/document-editor/pdf-studio/host-core";

/**
 * Stands in for the website's `@/lib/browser-request` inside the package. The signing adapters (signature requests,
 * validation, recipient) call `browserRequest`; in the SDK package that is the host's `request` (`StudioHost.request`),
 * so their calls carry the host's credentials and base URL like the editor's own host calls.
 */
export function browserRequest(input: RequestInfo | URL, init?: RequestInit) {
  return studioRequest(input, init);
}
