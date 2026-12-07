import { studioRequest } from "@/components/document-editor/pdf-studio/host-core";

/**
 * The three website reads the Fill & Sign "saved values" panel makes (the signed-in person's name and email, their
 * billing address and their organisations). In the Wellfriend website they are page-data modules; in the SDK package
 * they are these small reads through the host's `request`, so a host that serves the same three endpoints gets the
 * same prefill and a host that does not gets a panel with the date and title only (each read may fail on its own).
 * No other website module is bundled: see docs/editor/sdk-boundary.md.
 */
type Read = { signal?: AbortSignal };

async function json<T>(path: string, read: Read): Promise<T> {
  const response = await studioRequest(path, { signal: read.signal, credentials: "same-origin", headers: { Accept: "application/json" } });
  if (!response.ok) throw new Error(`${path} answered ${response.status}`);
  return (await response.json()) as T;
}

export type AccountUser = { name?: string | null; email?: string | null; customerId?: string | null; [key: string]: unknown };
export type OrganisationList = { organisations: { id: string; name: string; isActive: boolean; [key: string]: unknown }[] };

export async function accountUserPage(read: Read = {}): Promise<AccountUser> {
  return (await json<{ user: AccountUser }>("/api/user/account", read)).user;
}

export async function billingAddressPage(read: Read = {}): Promise<Record<string, unknown> | null> {
  return (await json<{ address: Record<string, unknown> | null }>("/api/billing/address", read)).address;
}

export function listOrganisations(signal?: AbortSignal): Promise<OrganisationList> {
  return json<OrganisationList>("/api/organisations", { signal });
}
