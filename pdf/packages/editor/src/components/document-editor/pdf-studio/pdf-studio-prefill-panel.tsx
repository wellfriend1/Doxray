"use client";

import * as React from "react";
import { CalendarDays, Building2, Mail, MapPin, FileText, User, IdCard, PenLine, Quote, Trash2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { accountUserPage } from "@/lib/page-data/account";
import { billingAddressPage } from "@/lib/page-data/billing";
import { listOrganisations } from "@/lib/organisations/api-client";

export type PrefillField = { id: string; label: string; value: string; icon: React.ComponentType<{ className?: string }> };

/** A saved snippet or signature (Rust `/api/document-platform/editor/pdf-snippets`). */
export type StudioSnippet = { id: string; kind: "TEXT" | "SIGNATURE"; label: string; value: string; updatedAt: string };

const SNIPPETS = "/api/document-platform/editor/pdf-snippets";

/** The user's saved snippets and signatures, with add and delete. */
export function useSnippets() {
  const [items, setItems] = React.useState<StudioSnippet[] | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  React.useEffect(() => {
    const controller = new AbortController();
    fetch(SNIPPETS, { credentials: "same-origin", signal: controller.signal })
      .then(async (response) => {
        if (!response.ok) throw new Error("Saved snippets could not be loaded. Try again in a moment.");
        setItems(((await response.json()) as { items: StudioSnippet[] }).items);
        setError(null);
      })
      .catch((failure: Error) => {
        if (controller.signal.aborted) return;
        setItems([]);
        setError(failure.message);
      });
    return () => controller.abort();
  }, []);
  const add = React.useCallback(async (kind: StudioSnippet["kind"], label: string, value: string) => {
    const response = await fetch(SNIPPETS, {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ kind, label, value }),
    });
    const body = (await response.json().catch(() => ({}))) as { snippet?: StudioSnippet; message?: string };
    if (!response.ok || !body.snippet) {
      setError(body.message ?? "The snippet could not be saved.");
      return null;
    }
    setItems((current) => [body.snippet!, ...(current ?? [])]);
    return body.snippet;
  }, []);
  const remove = React.useCallback(async (id: string) => {
    const response = await fetch(`${SNIPPETS}/${encodeURIComponent(id)}`, { method: "DELETE", credentials: "same-origin" });
    if (response.ok) setItems((current) => (current ?? []).filter((item) => item.id !== id));
  }, []);
  return { items, error, add, remove };
}

function addressText(address: Record<string, unknown> | null): string | null {
  if (!address) return null;
  const pick = (...keys: string[]) => {
    for (const key of keys) {
      const value = address[key];
      if (typeof value === "string" && value.trim()) return value.trim();
    }
    return null;
  };
  const parts = [
    pick("line1", "addressLine1", "street"),
    pick("line2", "addressLine2"),
    [pick("city"), pick("state", "region"), pick("postalCode", "postal_code", "zip")].filter(Boolean).join(" "),
    pick("country", "countryCode"),
  ].filter((part): part is string => Boolean(part && part.trim()));
  return parts.length ? parts.join(", ") : null;
}

function companyFrom(address: Record<string, unknown> | null) {
  const value = address?.companyName ?? address?.company;
  return typeof value === "string" && value.trim() ? value.trim() : null;
}

/**
 * Known facts to insert as text: the signed-in account, its billing address
 * and company, the active organisation, the document title and today's date.
 * Values come from the existing account, billing and organisation APIs.
 */
export function usePrefillFields(documentTitle: string) {
  const [fields, setFields] = React.useState<PrefillField[] | null>(null);
  const [failed, setFailed] = React.useState(false);
  React.useEffect(() => {
    const controller = new AbortController();
    const signal = controller.signal;
    void Promise.allSettled([
      accountUserPage({ signal }),
      billingAddressPage({ signal }),
      listOrganisations(signal),
    ]).then(([account, address, organisations]) => {
      if (signal.aborted) return;
      const out: PrefillField[] = [];
      const user = account.status === "fulfilled" ? account.value : null;
      const addressRecord = address.status === "fulfilled" ? (address.value as unknown as Record<string, unknown> | null) : null;
      if (user?.name) out.push({ id: "name", label: "Full name", value: user.name, icon: User });
      if (user?.email) out.push({ id: "email", label: "Email", value: user.email, icon: Mail });
      const company = companyFrom(addressRecord);
      const organisationsValue = organisations.status === "fulfilled" ? organisations.value : null;
      const active = organisationsValue?.organisations.find((org) => org.isActive) ?? null;
      if (active) out.push({ id: "organisation", label: "Organisation", value: active.name, icon: Building2 });
      if (company && company !== active?.name) out.push({ id: "company", label: "Company", value: company, icon: Building2 });
      const addressValue = addressText(addressRecord);
      if (addressValue) out.push({ id: "address", label: "Address", value: addressValue, icon: MapPin });
      if (user?.customerId) out.push({ id: "customer", label: "Customer ID", value: user.customerId, icon: IdCard });
      out.push({ id: "title", label: "Document title", value: documentTitle, icon: FileText });
      const now = new Date();
      out.push({
        id: "date-long",
        label: "Today",
        value: now.toLocaleDateString(undefined, { day: "numeric", month: "long", year: "numeric" }),
        icon: CalendarDays,
      });
      out.push({ id: "date-iso", label: "Today (ISO)", value: now.toISOString().slice(0, 10), icon: CalendarDays });
      setFailed(account.status === "rejected");
      setFields(out);
    });
    return () => controller.abort();
  }, [documentTitle]);
  return { fields, failed };
}

function SavedSnippets({
  snippets,
  onInsert,
  onPlaceSignature,
  onNewSignature,
}: {
  snippets: ReturnType<typeof useSnippets>;
  onInsert: (field: PrefillField) => void;
  onPlaceSignature: (snippet: StudioSnippet) => void;
  onNewSignature: () => void;
}) {
  const [label, setLabel] = React.useState("");
  const [value, setValue] = React.useState("");
  const items = snippets.items ?? [];
  const texts = items.filter((item) => item.kind === "TEXT");
  const signatures = items.filter((item) => item.kind === "SIGNATURE");
  return (
    <section className="space-y-2" aria-label="Saved snippets and signatures">
      <h3 className="text-label text-[var(--text-secondary)]">Signatures</h3>
      <ul className="grid grid-cols-2 gap-2">
        {signatures.map((item) => (
          <li key={item.id} className="relative rounded-lg border border-[var(--border-default)] bg-white p-1">
            <button type="button" className="block w-full" onClick={() => onPlaceSignature(item)} aria-label={`Place ${item.label}`}>
              {/* eslint-disable-next-line @next/next/no-img-element -- a data URL of the user's own signature */}
              <img src={`data:image/png;base64,${item.value}`} alt="" className="mx-auto h-10 object-contain" />
              <span className="block truncate font-ui text-[11px] text-[var(--text-tertiary)]">{item.label}</span>
            </button>
            <Button type="button" size="icon" variant="ghost" className="absolute right-0 top-0 size-6" aria-label={`Delete ${item.label}`} onClick={() => void snippets.remove(item.id)}>
              <Trash2 className="size-3" />
            </Button>
          </li>
        ))}
      </ul>
      <Button type="button" size="sm" variant="secondary" onClick={onNewSignature}>
        <PenLine className="size-4" /> New signature
      </Button>
      <h3 className="pt-2 text-label text-[var(--text-secondary)]">Saved snippets</h3>
      {texts.length ? (
        <ul className="divide-y divide-[var(--border-default)] rounded-lg border border-[var(--border-default)]">
          {texts.map((item) => (
            <li key={item.id} className="flex items-center gap-2 px-3 py-2">
              <Quote className="size-4 shrink-0 text-[var(--text-tertiary)]" />
              <div className="min-w-0 flex-1">
                <p className="text-help text-[var(--text-tertiary)]">{item.label}</p>
                <p className="truncate font-ui text-sm text-[var(--text-primary)]" title={item.value}>{item.value}</p>
              </div>
              <Button type="button" size="sm" variant="secondary" onClick={() => onInsert({ id: item.id, label: item.label, value: item.value, icon: Quote })}>Insert</Button>
              <Button type="button" size="icon" variant="ghost" aria-label={`Delete ${item.label}`} onClick={() => void snippets.remove(item.id)}>
                <Trash2 className="size-4" />
              </Button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-help text-[var(--text-tertiary)]">Save text you type often (an address, a clause) to insert it in any PDF.</p>
      )}
      <form
        className="space-y-2"
        onSubmit={(event) => {
          event.preventDefault();
          if (!label.trim() || !value.trim()) return;
          void snippets.add("TEXT", label.trim(), value.trim()).then((saved) => {
            if (saved) {
              setLabel("");
              setValue("");
            }
          });
        }}
      >
        <Input density="compact" aria-label="Snippet name" placeholder="Name" maxLength={60} value={label} onChange={(event) => setLabel(event.target.value)} />
        <Input density="compact" aria-label="Snippet text" placeholder="Text" maxLength={2000} value={value} onChange={(event) => setValue(event.target.value)} />
        <Button type="submit" size="sm" variant="secondary" disabled={!label.trim() || !value.trim()}>Save snippet</Button>
      </form>
      {snippets.error ? <p className="text-help text-[var(--text-warning)]">{snippets.error}</p> : null}
    </section>
  );
}

export function PdfStudioPrefillPanel({
  fields,
  failed,
  onInsert,
  snippets,
  onPlaceSignature,
  onNewSignature,
}: {
  fields: PrefillField[] | null;
  failed: boolean;
  onInsert: (field: PrefillField) => void;
  snippets: ReturnType<typeof useSnippets>;
  onPlaceSignature: (snippet: StudioSnippet) => void;
  onNewSignature: () => void;
}) {
  if (!fields) return <p className="text-help text-[var(--text-tertiary)]">Loading your details…</p>;
  return (
    <div className="space-y-4">
      <SavedSnippets snippets={snippets} onInsert={onInsert} onPlaceSignature={onPlaceSignature} onNewSignature={onNewSignature} />
      <div className="space-y-2">
      <h3 className="text-label text-[var(--text-secondary)]">Your details</h3>
      <p className="text-help text-[var(--text-secondary)]">Choose a field, then click the page where it goes. It is added as real text in the font selected under Properties.</p>
      {failed ? <p className="text-help text-[var(--text-warning)]">Your account details could not be read; only document facts are listed.</p> : null}
      <ul className="divide-y divide-[var(--border-default)] rounded-lg border border-[var(--border-default)]">
        {fields.map((field) => {
          const Icon = field.icon;
          return (
            <li key={field.id} className="flex items-center gap-2 px-3 py-2">
              <Icon className="size-4 shrink-0 text-[var(--text-tertiary)]" />
              <div className="min-w-0 flex-1">
                <p className="text-help text-[var(--text-tertiary)]">{field.label}</p>
                <p className="truncate font-ui text-sm text-[var(--text-primary)]" title={field.value}>{field.value}</p>
              </div>
              <Button type="button" size="sm" variant="secondary" onClick={() => onInsert(field)} aria-label={`Insert ${field.label}`}>
                Insert
              </Button>
            </li>
          );
        })}
      </ul>
      </div>
    </div>
  );
}
