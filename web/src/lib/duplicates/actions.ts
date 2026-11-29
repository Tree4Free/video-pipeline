import { api, idempotencyHeaders, unwrap } from '$lib/api';
import type { Schemas } from '$lib/api';

export type DuplicateAction = Schemas['DuplicateAction'];

export interface ActionMeta {
  /** Button label. */
  label: string;
  /** Dialog confirm button label. */
  confirmLabel: string;
  danger: boolean;
  /** Consequences, see design doc 5.8. */
  consequence: string;
}

export const ACTIONS: Record<DuplicateAction, ActionMeta> = {
  replace: {
    label: 'Neue Datei übernehmen',
    confirmLabel: 'Übernehmen',
    danger: true,
    consequence:
      'Das Bestandsvideo wird ersetzt und landet im Papierkorb. Die neue Datei wird weiterverarbeitet.'
  },
  discard: {
    label: 'Neue Datei verwerfen',
    confirmLabel: 'Verwerfen',
    danger: true,
    consequence:
      'Die neue Datei wird als Duplikat verworfen und landet im Papierkorb. Das Bestandsvideo bleibt unverändert.'
  },
  not_duplicate: {
    label: 'Kein Duplikat',
    confirmLabel: 'Kein Duplikat',
    danger: false,
    consequence:
      'Beide Videos bleiben erhalten; die neue Datei wird normal weiterverarbeitet. Das Paar wird nicht erneut als Duplikat gemeldet.'
  },
  defer: {
    label: 'Später entscheiden',
    confirmLabel: 'Zurückstellen',
    danger: false,
    consequence: 'Der Fall bleibt offen und es wird nichts verändert.'
  }
};

export const ACTION_ORDER: DuplicateAction[] = ['replace', 'discard', 'not_duplicate', 'defer'];

/** Sends the decision (`POST /duplicates/{id}/resolve`, 202). Throws `ApiError`. */
export async function resolveDuplicate(
  id: number,
  action: DuplicateAction,
  note?: string
): Promise<void> {
  const body: Schemas['DuplicateResolveRequest'] = { action };
  const trimmed = note?.trim();
  if (trimmed) body.note = trimmed;
  unwrap(
    await api.POST('/duplicates/{duplicate_id}/resolve', {
      params: { path: { duplicate_id: id } },
      body,
      headers: idempotencyHeaders()
    })
  );
}
