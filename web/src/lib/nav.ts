/** Bereiche der UI (Design-Doc 9). `apiArea` entspricht `x-ui-area` in openapi.yaml. */
export interface Area {
  path: string;
  label: string;
  apiArea: string;
}

export const areas: Area[] = [
  { path: '/', label: 'Dashboard', apiArea: 'Dashboard' },
  { path: '/services', label: 'Services', apiArea: 'Services' },
  { path: '/videos', label: 'Videos', apiArea: 'Videos' },
  { path: '/duplicates', label: 'Duplikate', apiArea: 'Duplikate' },
  { path: '/rejects', label: 'Rejects', apiArea: 'Rejects' },
  { path: '/unsorted', label: 'Unsortiert', apiArea: 'Unsortiert' },
  { path: '/artists', label: 'Künstler', apiArea: 'Künstler' },
  { path: '/trash', label: 'Papierkorb', apiArea: 'Papierkorb' },
  { path: '/settings', label: 'Einstellungen', apiArea: 'Einstellungen' },
  { path: '/events', label: 'Event-Log', apiArea: 'Event-Log' },
  { path: '/logs', label: 'Logs', apiArea: 'Logs' }
];
