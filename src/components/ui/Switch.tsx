import { InputHTMLAttributes } from "react";

interface SwitchProps extends Omit<InputHTMLAttributes<HTMLInputElement>, "onChange" | "type"> {
  checked: boolean;
  onChange: (checked: boolean) => void;
}

/** For settings that apply at once; choices confirmed later stay checkboxes. */
export function Switch({ checked, onChange, className = "", ...props }: SwitchProps) {
  return (
    <span className={`relative inline-flex h-4 w-7 flex-shrink-0 ${className}`}>
      <input
        type="checkbox"
        role="switch"
        checked={checked}
        onChange={(event) => onChange(event.target.checked)}
        className="peer size-full appearance-none rounded-full bg-border-light transition-colors duration-[180ms] checked:bg-accent cursor-pointer disabled:opacity-40 disabled:cursor-default"
        {...props}
      />
      <span
        aria-hidden="true"
        className="pointer-events-none absolute left-0.5 top-0.5 size-3 rounded-full bg-white shadow-sm transition-transform duration-[180ms] ease-enter peer-checked:translate-x-3"
      />
    </span>
  );
}
