import { describe, expect, it } from 'vitest';
import { compareVersions } from './semver';

describe('compareVersions', () => {
  it('compares numeric segments and pads missing ones with zeros', () => {
    expect(compareVersions(' 1.7.0 ', '1.7')).toBe(0);
    expect(compareVersions('1.7', '1.7.1')).toBe(-1);
    expect(compareVersions('1.10', '1.9.99')).toBe(1);
  });

  it.each(['abc', '1.x.0', '', '1e2', '0x10'])('rejects %s', (version) => {
    expect(compareVersions('1.7.0', version)).toBeNull();
    expect(compareVersions(version, '1.7.0')).toBeNull();
  });
});
