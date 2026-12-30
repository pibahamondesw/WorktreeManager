import { ButtonHTMLAttributes, ReactNode } from "react";
import { SpinnerIcon } from "./Icons";

type Variant = "primary" | "secondary" | "danger" | "danger-ghost" | "ghost";
type Size = "xs" | "sm" | "md" | "lg" | "icon";

const variants: Record<Variant, string> = {
  primary: "bg-accent text-white hover:bg-accent-hover disabled:opacity-40",
  secondary:
    "bg-bg-tertiary text-text-primary hover:bg-bg-hover border border-border disabled:opacity-40",
  danger: "bg-danger/10 text-danger hover:bg-danger/20 disabled:opacity-40",
  "danger-ghost": "bg-transparent text-danger hover:bg-danger/10 disabled:opacity-40",
  ghost:
    "bg-transparent text-text-secondary hover:bg-bg-hover hover:text-text-primary disabled:opacity-40",
};

const sizes: Record<Size, string> = {
  xs: "min-h-6 px-2 py-0.5 text-xs",
  sm: "min-h-7 px-3 py-1 text-xs",
  md: "min-h-8 px-4 py-1 text-xs",
  lg: "px-4 py-2 text-sm",
  icon: "size-7 shrink-0",
};

interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: Variant;
  size?: Size;
  children: ReactNode;
  loading?: boolean;
}

export function Button({
  variant = "primary",
  size = "lg",
  children,
  className = "",
  loading,
  disabled,
  ...props
}: ButtonProps) {
  return (
    <button
      className={`inline-flex items-center justify-center gap-2 rounded-lg font-medium transition-[color,background-color,border-color,scale] duration-100 enabled:active:scale-[0.97] motion-reduce:active:scale-100 cursor-pointer ${sizes[size]} ${variants[variant]} ${className}`}
      disabled={disabled || loading}
      {...props}
    >
      {loading && <SpinnerIcon size={16} />}
      {children}
    </button>
  );
}
