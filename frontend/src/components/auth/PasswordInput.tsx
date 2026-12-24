import { useState, type ChangeEvent } from "react";
import { Input } from "@cloudflare/kumo";
import { Eye, EyeSlash } from "@phosphor-icons/react";

interface PasswordInputProps {
  id: string;
  name?: string;
  label: string;
  value: string;
  onChange: (value: string) => void;
  autoComplete: string;
  placeholder?: string;
  disabled?: boolean;
  hint?: string;
}

/**
 * Password field with a visible label and an in-field show/hide toggle. The
 * toggle keeps a 36px hit area inside the 48px auth input and exposes the
 * current action through aria-label.
 */
export function PasswordInput({
  id,
  name,
  label,
  value,
  onChange,
  autoComplete,
  placeholder,
  disabled,
  hint,
}: PasswordInputProps) {
  const [visible, setVisible] = useState(false);
  const hintId = hint ? `${id}-hint` : undefined;

  const handleChange = (event: ChangeEvent<HTMLInputElement>) => {
    onChange(event.target.value);
  };

  return (
    <div>
      <label htmlFor={id} className="field-label">
        {label}
      </label>
      <div className="relative">
        <Input
          id={id}
          name={name ?? id}
          type={visible ? "text" : "password"}
          autoComplete={autoComplete}
          size="lg"
          placeholder={placeholder}
          value={value}
          onChange={handleChange}
          disabled={disabled}
          aria-describedby={hintId}
          className="h-12 w-full rounded-xl pr-12 pl-4 text-[0.9375rem] focus:!ring-[var(--app-accent)] disabled:text-kumo-default"
        />
        <button
          type="button"
          onClick={() => setVisible((next) => !next)}
          aria-label={visible ? "隐藏密码" : "显示密码"}
          aria-pressed={visible}
          title={visible ? "隐藏密码" : "显示密码"}
          disabled={disabled}
          className="absolute top-1/2 right-1.5 flex size-9 -translate-y-1/2 items-center justify-center rounded-lg text-kumo-subtle transition-colors hover:bg-kumo-tint hover:text-kumo-default disabled:opacity-50"
        >
          {visible ? (
            <EyeSlash className="size-4" aria-hidden />
          ) : (
            <Eye className="size-4" aria-hidden />
          )}
        </button>
      </div>
      {hint && (
        <p id={hintId} className="field-hint">
          {hint}
        </p>
      )}
    </div>
  );
}
