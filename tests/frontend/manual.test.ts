import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { FakeEl, installFakeDom } from "./fake-dom.ts";
import type { PipelineReport } from "../../src/types.ts";

installFakeDom();
const { manualList } = await import("../../src/manual.ts");

const report = (over: Partial<PipelineReport> = {}): PipelineReport => ({
  dry_run: false,
  source_os: "windows",
  target_os: "windows",
  gate: { chunks_verified: 1, bytes_verified: 1, boot_files_verified: 0, legacy_unchecked: false },
  files: [],
  registry: [],
  boot: { result: "not_in_bundle" },
  packages: [],
  extensions: [],
  manual: [
    { name: "Obscure Tool", hint: "Choco obscure-tool", reason: "winget: not found; scoop: not found; chocolatey: Chocolatey is not installed on this system" },
    { name: "Some Tool", hint: "", reason: "no package id was recorded; install it manually" },
  ],
  warnings: [],
  ...over,
});

describe("manual installation list", () => {
  it("keeps every app with the reason it could not be installed", () => {
    const box = manualList(report()) as unknown as FakeEl;
    assert.equal(box.querySelector("h3")!.textContent, "Needs manual installation");
    assert.match(box.querySelector("p")!.textContent, /^2 apps could not be installed automatically/);
    const items = box.byClass("item");
    assert.deepEqual(items.map((i) => i.byClass("item-name")[0].textContent), ["Obscure Tool", "Some Tool"]);
    assert.match(items[0].textContent, /Choco obscure-tool\. winget: not found; scoop: not found/);
    assert.match(items[1].textContent, /no package id was recorded/);
  });

  it("is worded as a forecast for a simulation and uses the singular for one app", () => {
    const box = manualList(report({ dry_run: true, manual: [report().manual[0]] })) as unknown as FakeEl;
    assert.equal(box.querySelector("h3")!.textContent, "Would need manual installation");
    assert.match(box.querySelector("p")!.textContent, /^1 app could not/);
  });
});
