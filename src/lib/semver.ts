function parseVersionParts(s: string): number[] | null {
  const parts: number[] = [];
  for (const seg of s.split('.')) {
    const trimmed = seg.trim();
    // Only plain digits — mirrors Rust's `parse::<u64>()` which rejects
    // scientific notation ("1e2"), hex ("0x10"), etc. `Number()` would
    // accept those, causing a frontend/backend mismatch.
    if (!/^\d+$/.test(trimmed)) return null;
    parts.push(Number(trimmed));
  }
  return parts;
}

/**
 * Compare two dot-separated numeric versions.
 * Returns -1 if a < b, 0 if equal, 1 if a > b.
 * Malformed segments (non-digits) => null (conservative).
 * Missing segments count as 0, so "1.7" == "1.7.0".
 */
export function compareVersions(a: string, b: string): number | null {
  const aParts = parseVersionParts(a);
  const bParts = parseVersionParts(b);
  if (aParts === null || bParts === null) return null;
  const len = Math.max(aParts.length, bParts.length);
  for (let i = 0; i < len; i++) {
    const av = aParts[i] ?? 0;
    const bv = bParts[i] ?? 0;
    if (av < bv) return -1;
    if (av > bv) return 1;
  }
  return 0;
}
