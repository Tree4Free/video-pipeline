declare global {
  interface ImportMetaEnv {
    readonly VITE_VP_MOCK?: string;
  }
  /** Commit the UI was built from (12 chars or `unknown`), injected via Vite `define`. */
  const __VP_COMMIT__: string;
  const __VP_COMMIT_DIRTY__: boolean;
}
export {};
