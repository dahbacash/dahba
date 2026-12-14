import type { ButtonHTMLAttributes } from "react";

/**
 * A button that shows its own work. While `busy` it is a little darker, a ring turns where its
 * words were, and it takes no press. The words keep their room, so the button keeps its size.
 * No bar stands beside such a button: the thing that was pressed is the thing that says so.
 * (Its words are `.says`: `.words` is a seed phrase, with rules of its own for what is in it.)
 */
export function Button({ busy, className = "btn primary wide big", children, ...rest }: { busy: boolean } & ButtonHTMLAttributes<HTMLButtonElement>) {
  return (
    <button {...rest} className={`${className} works${busy ? " working" : ""}`} disabled={busy || rest.disabled} aria-busy={busy || undefined}>
      <span className="says">{children}</span>
      <i className="ring" aria-hidden />
    </button>
  );
}
