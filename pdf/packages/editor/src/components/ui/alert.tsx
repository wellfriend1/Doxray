import * as React from "react";
import { AlertCircle, CheckCircle2, Info, type LucideIcon } from "lucide-react";

import { cn } from "@/lib/utils";

type AlertTone = "info" | "success" | "warning" | "danger";

const TONE: Record<AlertTone, { icon: LucideIcon; className: string; iconClassName: string }> = {
  info: {
    icon: Info,
    className: "border-[var(--status-info-border)] bg-[var(--status-info-bg)] text-[var(--text-info)]",
    iconClassName: "text-[var(--text-info)]",
  },
  success: {
    icon: CheckCircle2,
    className: "border-[var(--status-success-border)] bg-[var(--status-success-bg)] text-[var(--text-success)]",
    iconClassName: "text-[var(--text-success)]",
  },
  warning: {
    icon: AlertCircle,
    className: "border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] text-[var(--text-warning)]",
    iconClassName: "text-[var(--text-warning)]",
  },
  danger: {
    icon: AlertCircle,
    className: "border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] text-[var(--text-danger)]",
    iconClassName: "text-[var(--text-danger)]",
  },
};

/**
 * Compact inline alert: an icon-led message used for form errors, info, and
 * confirmations. This is the single pattern for "show the error with an icon"
 * across the app — never render a bare red sentence.
 */
export function Alert({
  tone = "info",
  children,
  icon,
  className,
  role,
}: {
  tone?: AlertTone;
  children: React.ReactNode;
  icon?: LucideIcon;
  className?: string;
  role?: "alert" | "status";
}) {
  const config = TONE[tone];
  const Icon = icon ?? config.icon;
  return (
    <div
      role={role ?? (tone === "danger" ? "alert" : "status")}
      className={cn(
        "flex items-start gap-2 rounded-lg border px-3 py-2 text-body-sm",
        config.className,
        className
      )}
    >
      <Icon size={16} aria-hidden="true" className={cn("mt-0.5 shrink-0", config.iconClassName)} />
      <span className="min-w-0 flex-1">{children}</span>
    </div>
  );
}
