import { describe, expect, it } from 'vitest';
import {
  libraryMovedReasonLabel,
  rejectReasonLabel,
  sortFailureLabel,
  trashKindLabel
} from './labels';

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

describe('rename labels', () => {
  it('failure_and_moved_reason_labels_are_complete', () => {
    expect(Object.keys(sortFailureLabel)).toHaveLength(7);
    expect(Object.keys(libraryMovedReasonLabel)).toHaveLength(4);
    for (const l of [
      ...Object.values(sortFailureLabel),
      ...Object.values(libraryMovedReasonLabel)
    ]) {
      expect(l.trim()).not.toBe('');
    }
  });
});
