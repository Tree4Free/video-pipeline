import { describe, expect, it } from 'vitest';
import { loginUrl, safeNext } from './session-events';

describe('safeNext', () => {
  it('redirect_target_only_relative_paths', () => {
    expect(safeNext('/videos?x=1')).toBe('/videos?x=1');
    expect(safeNext('https://evil.example')).toBe('/');
    expect(safeNext('//evil.example')).toBe('/');
    expect(safeNext('/\\evil.example')).toBe('/');
    expect(safeNext(null)).toBe('/');
    expect(safeNext('')).toBe('/');
  });

  it('builds_login_url_with_next', () => {
    expect(loginUrl('/videos?x=1')).toBe('/login?next=%2Fvideos%3Fx%3D1');
    expect(loginUrl('/')).toBe('/login');
    expect(loginUrl('/login?next=/x')).toBe('/login');
  });
});
