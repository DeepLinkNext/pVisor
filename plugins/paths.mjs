import path from "node:path";

// Equality counts as containment. Callers resolve symlinks before comparing.
export function within(parent, child) {
  const relative = path.relative(parent, child);
  return relative !== ".." && !relative.startsWith(`..${path.sep}`) && !path.isAbsolute(relative);
}

export function overlaps(a, b) {
  return within(a, b) || within(b, a);
}
