const HUNK = /^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@/;

export function addedLinesFromDiff(diff: string): number[] {
  const added = new Set<number>();
  let current: number | null = null;
  let inHeader = false;
  for (const line of diff.split(/\r?\n/)) {
    const hunk = HUNK.exec(line);
    if (hunk !== null) {
      current = Number(hunk[1]);
      inHeader = false;
      continue;
    }
    if (current === null && line.startsWith("--- ")) {
      inHeader = true;
      continue;
    }
    if (current === null && line.startsWith("+++ ")) {
      current = 1;
      inHeader = false;
      continue;
    }
    if (inHeader || current === null) {
      continue;
    }
    if (line.startsWith("+")) {
      added.add(current);
      current += 1;
    } else if (line.startsWith(" ")) {
      current += 1;
    }
  }
  return [...added].sort((a, b) => a - b);
}
