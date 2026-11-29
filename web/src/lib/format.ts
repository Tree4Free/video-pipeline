// Display helpers shared by the web areas. All output uses the de-DE locale.
const LOCALE = 'de-DE';
const DASH = '–';

const UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'] as const;

/** Binary size, e.g. `1,4 GiB`. Negative values keep their sign. */
export function formatBytes(n: number | null | undefined): string {
  if (n == null || !Number.isFinite(n)) return DASH;
  const sign = n < 0 ? '-' : '';
  let v = Math.abs(n);
  let i = 0;
  while (v >= 1024 && i < UNITS.length - 1) {
    v /= 1024;
    i += 1;
  }
  const digits = i === 0 || v >= 100 ? 0 : 1;
  const text = new Intl.NumberFormat(LOCALE, {
    minimumFractionDigits: digits,
    maximumFractionDigits: digits
  }).format(v);
  return `${sign}${text} ${UNITS[i]}`;
}

/** `42 s`, `3 min 05 s`, `1 h 05 min`; `null`/invalid → `–`. */
export function formatDuration(seconds: number | null | undefined): string {
  if (seconds == null || !Number.isFinite(seconds) || seconds < 0) return DASH;
  const total = Math.round(seconds);
  if (total < 60) return `${total} s`;
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const pad = (x: number) => String(x).padStart(2, '0');
  if (h > 0) return `${h} h ${pad(m)} min`;
  return `${m} min ${pad(s)} s`;
}

function percent(value: number | null | undefined, digits: number): string {
  if (value == null || !Number.isFinite(value)) return DASH;
  return `${new Intl.NumberFormat(LOCALE, {
    minimumFractionDigits: digits,
    maximumFractionDigits: digits
  }).format(value)} %`;
}

/** Input is a ratio in 0–1 (e.g. `error_rate`). */
export function formatPercent01(x: number | null | undefined, digits = 1): string {
  return percent(x == null ? x : x * 100, digits);
}

/** Input is already a percentage in 0–100 (e.g. `EncodeProgress.percent`). */
export function formatPercent100(x: number | null | undefined, digits = 1): string {
  return percent(x, digits);
}

/** `vor 12 s`, `vor 3 min`, `vor 2 h`, `vor 4 d`. `now` is injectable for tests. */
export function formatRelative(
  iso: string | null | undefined,
  now: Date | number = Date.now()
): string {
  if (!iso) return DASH;
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return DASH;
  const diff = Math.max(0, Math.round((+now - t) / 1000));
  if (diff < 60) return `vor ${diff} s`;
  if (diff < 3600) return `vor ${Math.floor(diff / 60)} min`;
  if (diff < 86_400) return `vor ${Math.floor(diff / 3600)} h`;
  return `vor ${Math.floor(diff / 86_400)} d`;
}

/** Plain decimal number, e.g. `1,1`. */
export function formatNumber(n: number | null | undefined, digits = 0): string {
  if (n == null || !Number.isFinite(n)) return DASH;
  return new Intl.NumberFormat(LOCALE, {
    minimumFractionDigits: digits,
    maximumFractionDigits: digits
  }).format(n);
}
