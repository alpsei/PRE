/// <reference types="vite/client" />

interface ImportMetaEnv {
  /** "1" only in the browser preview build (`npm run preview:mock`). */
  readonly VITE_PREVIEW?: string;
}
