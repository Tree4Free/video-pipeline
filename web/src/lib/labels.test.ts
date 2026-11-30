import { describe, expect, it } from 'vitest';
import { rejectReasonLabel, trashKindLabel } from './labels';

describe('labels', () => {
  it('reject_reasons_have_non_empty_german_labels', () => {
    expect(Object.keys(rejectReasonLabel)).toHaveLength(9);
    for (const label of Object.values(rejectReasonLabel)) expect(label.trim()).not.toBe('');
    expect(rejectReasonLabel.TOO_SHORT).toBe('zu kurz');
    expect(rejectReasonLabel.PROBE_FAILED).toBe('Analyse fehlgeschlagen');
  });

  it('trash_kinds_have_non_empty_german_labels', () => {
    expect(Object.keys(trashKindLabel)).toHaveLength(4);
    for (const label of Object.values(trashKindLabel)) expect(label.trim()).not.toBe('');
  });
});
