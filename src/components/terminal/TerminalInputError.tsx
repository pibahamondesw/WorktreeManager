export function TerminalInputError({ message }: { message: string }) {
  return (
    <p
      role="alert"
      className="absolute bottom-2 left-2 right-2 px-3 py-1.5 rounded-md border border-border bg-bg-active text-xs text-danger select-text"
    >
      {message}
    </p>
  );
}
