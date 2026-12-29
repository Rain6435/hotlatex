/// <reference types="vite/client" />

/** Where the files made by `tools/xetex-wasm` and `tools/pdftex-wasm` are hosted. */
export const TEX_BASE_URL: string = new URL(
  (import.meta.env.VITE_TEX_URL as string | undefined) ?? `${import.meta.env.BASE_URL}tex/`,
  self.location.origin,
).href;
