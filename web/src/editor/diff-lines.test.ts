import { describe, expect, it } from "vitest";

import { addedLinesFromDiff } from "./diff-lines";

describe("addedLinesFromDiff", () => {
  it("extracts added line numbers across multiple unified diff hunks", () => {
    const diff = [
      "--- a/docs/notes.md",
      "+++ b/docs/notes.md",
      "@@ -1,3 +1,4 @@",
      " # Notes",
      "+Added second line",
      " Existing line",
      "-Removed line",
      "+Replacement line",
      "@@ -10,2 +11,3 @@",
      " Context",
      "+Tail line",
      "\\ No newline at end of file",
    ].join("\n");
    expect(addedLinesFromDiff(diff)).toEqual([2, 4, 12]);
  });

  it("extracts all added lines for a newly added file", () => {
    const diff = [
      "--- /dev/null",
      "+++ b/docs/new.md",
      "@@ -0,0 +1,3 @@",
      "+# New",
      "+",
      "+Body",
    ].join("\r\n");
    expect(addedLinesFromDiff(diff)).toEqual([1, 2, 3]);
  });

  it("handles minimal diffs without hunk headers", () => {
    const diff = "--- /dev/null\n+++ b/docs/notes.md\n+# Notes\n+Line two\n";
    expect(addedLinesFromDiff(diff)).toEqual([1, 2]);
  });

  it("returns empty for diffs with no added lines", () => {
    const diff =
      "--- a/docs/a.md\n+++ b/docs/a.md\n@@ -1,2 +1,1 @@\n # A\n-gone\n";
    expect(addedLinesFromDiff(diff)).toEqual([]);
  });

  it("preserves highlights when hunk lines start with -- or ++", () => {
    const diff = [
      "--- a/docs/notes.md",
      "+++ b/docs/notes.md",
      "@@ -1,3 +1,4 @@",
      " # Notes",
      "--- removed flag",
      "+++ added marker",
      "+following line",
      " tail",
    ].join("\n");
    expect(addedLinesFromDiff(diff)).toEqual([2, 3]);
  });
});
