interface BadgeProps {
  children: string;
  variant?: "default" | "success" | "warning" | "danger" | "accent";
  subtle?: boolean;
}

const variantClasses: Record<NonNullable<BadgeProps["variant"]>, string> = {
  default: "bg-bg-tertiary text-text-secondary",
  success: "bg-success/15 text-success",
  warning: "bg-warning/15 text-warning",
  danger: "bg-danger/15 text-danger",
  accent: "bg-accent/15 text-accent",
};

const subtleVariantClasses: Record<NonNullable<BadgeProps["variant"]>, string> = {
  default: "bg-bg-tertiary text-text-secondary",
  success:
    "bg-success/15 text-[color-mix(in_srgb,var(--color-success)_65%,var(--color-text-primary))]",
  warning:
    "bg-warning/15 text-[color-mix(in_srgb,var(--color-warning)_65%,var(--color-text-primary))]",
  danger:
    "bg-danger/15 text-[color-mix(in_srgb,var(--color-danger)_65%,var(--color-text-primary))]",
  accent:
    "bg-accent/15 text-[color-mix(in_srgb,var(--color-accent)_65%,var(--color-text-primary))]",
};

export function Badge({ children, variant = "default", subtle = false }: BadgeProps) {
  const tone = subtle ? subtleVariantClasses[variant] : `font-medium ${variantClasses[variant]}`;
  return (
    <span className={`inline-flex items-center rounded-md px-2 py-0.5 text-xs ${tone}`}>
      {children}
    </span>
  );
}
