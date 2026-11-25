import { goto } from '$app/navigation';
import { onUnauthorized } from '../session-events';
import { LiveSocket } from './socket.svelte';

/** App-weite Instanz; das Wurzel-Layout verbindet sie nach erfolgreicher Anmeldung. */
export const live = new LiveSocket({ onUnauthorized: () => onUnauthorized(goto) });

export { LiveSocket } from './socket.svelte';
export type * from './types';
