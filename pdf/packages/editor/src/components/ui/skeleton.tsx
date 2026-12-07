import { cn } from "@/lib/utils";

export function Skeleton({
  className,
  ...props
}: React.HTMLAttributes<HTMLDivElement>) {
  return (
    <div
      className={cn(
        "animate-pulse rounded-md bg-[var(--bg-hover)] motion-reduce:animate-none",
        className
      )}
      {...props}
    />
  );
}

/**
 * A text line's box with a placeholder bar inside: the zero-width space gives
 * the line the real text's font metrics, so its height matches the loaded line.
 */
export function SkeletonLine({ className, barClassName }: { className: string; barClassName: string }) {
  return (
    <div className={className}>
      <Skeleton className={cn("inline-block h-[0.75em] max-w-full align-middle", barClassName)} />
      {"\u200b"}
    </div>
  );
}
