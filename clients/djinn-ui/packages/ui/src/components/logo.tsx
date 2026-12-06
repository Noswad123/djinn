import { type ComponentProps } from "solid-js"

export const Mark = (props: { class?: string }) => {
  return (
    <svg
      data-component="logo-mark"
      role="img"
      aria-label="Djinn"
      classList={{ [props.class ?? ""]: !!props.class }}
      viewBox="0 0 16 20"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
    >
      <path data-slot="logo-logo-mark-shadow" d="M4 12L8 8H12V12L8 16H4Z" fill="var(--icon-weak-base)" />
      <path
        data-slot="logo-logo-mark-o"
        fill-rule="evenodd"
        d="M0 0H9L16 7V13L9 20H0ZM4 4V16H7.5L12 11.5V8.5L7.5 4Z"
        fill="var(--icon-strong-base)"
      />
    </svg>
  )
}

export const Splash = (props: Pick<ComponentProps<"svg">, "ref" | "class">) => {
  return (
    <svg
      ref={props.ref}
      data-component="logo-splash"
      role="img"
      aria-label="Djinn"
      classList={{ [props.class ?? ""]: !!props.class }}
      viewBox="0 0 80 100"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
    >
      <g transform="scale(5)">
        <path d="M4 12L8 8H12V12L8 16H4Z" fill="var(--icon-base)" />
        <path
          fill-rule="evenodd"
          d="M0 0H9L16 7V13L9 20H0ZM4 4V16H7.5L12 11.5V8.5L7.5 4Z"
          fill="var(--icon-strong-base)"
        />
      </g>
    </svg>
  )
}

export const Logo = (props: { class?: string }) => {
  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      viewBox="0 0 234 42"
      role="img"
      aria-label="Djinn"
      fill="none"
      classList={{ [props.class ?? ""]: !!props.class }}
    >
      <g fill="var(--icon-strong-base)">
        <path fill-rule="evenodd" d="M0 6H18L30 18V24L18 36H0ZM6 12V30H15L24 21L15 12Z" />
        <path d="M44 6H78V27L69 36H53L44 27V21H50V24L56 30H66L72 24V12H44Z" />
        <path d="M94 6H124V12H112V30H124V36H94V30H106V12H94Z" />
        <path d="M140 36V6H146L174 26V6H180V36H174L146 16V36Z" />
        <path d="M194 36V6H200L228 26V6H234V36H228L200 16V36Z" />
      </g>
    </svg>
  )
}
