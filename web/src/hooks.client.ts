// MSW nur per dynamischem Import und nur im Mock-Modus, damit es nicht im Produktions-Bundle landet.
if (import.meta.env.VITE_VP_MOCK === '1') {
  const { worker } = await import('./mocks/browser');
  await worker.start({ onUnhandledRequest: 'bypass' });
}
