import { readFileSync } from "node:fs";
import { expect, it } from "vitest";

// examples/readme.ts is the single source of the guide's code (docs/guide/typescript-sdk.md, published
// with the docs): each region must appear there verbatim.
it("the guide quotes every region of examples/readme.ts", () => {
  const examples = readFileSync(new URL("../examples/readme.ts", import.meta.url), "utf8");
  const guide = readFileSync(new URL("../../../docs/guide/typescript-sdk.md", import.meta.url), "utf8");
  const regions = [...examples.matchAll(/ {2}\/\/ #region (\w+)\n([\s\S]*?) {2}\/\/ #endregion/g)];
  expect(regions.length).toBeGreaterThanOrEqual(4);
  for (const [, name, body] of regions) {
    const snippet = body!
      .split("\n")
      .map((l) => l.replace(/^ {2}/, ""))
      .join("\n")
      .trim();
    expect(guide, `the guide is out of date with the "${name}" example`).toContain(snippet);
  }
});
