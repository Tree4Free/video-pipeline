// Entkoppelt den 401-Handler des API-Clients vom Sitzungs-Store (vermeidet Importzyklus).
type Goto = (url: string) => unknown;

let clearHandler: (() => void) | undefined;

export function setSessionClearHandler(fn: () => void): void {
  clearHandler = fn;
}

/** Erlaubt nur relative Pfade innerhalb der App (Schutz gegen Open Redirect). */
export function safeNext(next: string | null | undefined): string {
  if (!next || !next.startsWith('/') || next.startsWith('//') || next.includes('\\')) return '/';
  return next;
}

export function loginUrl(path?: string): string {
  const here =
    path ?? (typeof location === 'undefined' ? '/' : location.pathname + location.search);
  return here === '/' || here.startsWith('/login')
    ? '/login'
    : `/login?next=${encodeURIComponent(here)}`;
}

export function onUnauthorized(goto: Goto): void {
  clearHandler?.();
  void goto(loginUrl());
}
