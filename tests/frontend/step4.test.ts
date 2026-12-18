import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { FakeEl, flush, installFakeDom } from "./fake-dom.ts";
import type { PipelineReport } from "../../src/types.ts";

installFakeDom();
const { state } = await import("../../src/state.ts");
const { createStep4 } = await import("../../src/step4.ts");

const done = { chunks_verified: 1, bytes_verified: 1, boot_files_verified: 0, legacy_unchecked: false };
const report = (manual: PipelineReport["manual"], dry_run = false): PipelineReport => ({
  dry_run, source_os: "windows", target_os: "windows", gate: done, files: [], registry: [], boot: { result: "not_in_bundle" },
  packages: [{ label: "Obscure Tool (Choco obscure-tool)", status: "failed", detail: "not found", attempts: 1 }],
  extensions: [], manual, warnings: [],
});

async function runRestore(r: PipelineReport) {
  installFakeDom();
  const stub = (globalThis as unknown as { __stub: { report: PipelineReport; calls: { args: Record<string, unknown> }[] } }).__stub;
  stub.report = r;
  // Started like `--auto-restore`: the step begins on its own.
  state.launch = { auto_restore: true, dry_run: r.dry_run, bundle: String.raw`E:\PRE_RECOVERY`, target_user: null, os: "windows" };
  const marked: number[] = [];
  const step = createStep4({ go() {}, markDone: (n: number) => marked.push(n), gauge: {} as never });
  step.onShow?.();
  await flush();
  await flush();
  return { page: step.page as unknown as FakeEl, calls: stub.calls, marked };
}

describe("step 4 report", () => {
  it("puts apps nothing could install on the manual list, with their reasons", async () => {
    const { page, marked } = await runRestore(report([{ name: "Obscure Tool", hint: "Choco obscure-tool", reason: "winget: not found; scoop: not found" }]));
    const list = page.byClass("manual-list")[0];
    assert.ok(list, "the manual list is shown");
    assert.equal(list.querySelector("h3")!.textContent, "Needs manual installation");
    assert.match(list.textContent, /Obscure Tool/);
    assert.match(list.textContent, /winget: not found; scoop: not found/);
    assert.deepEqual(marked, [3]);
  });

  it("shows no manual list when everything was installed", async () => {
    const { page } = await runRestore(report([]));
    assert.equal(page.byClass("manual-list").length, 0);
  });

  it("sends the Scoop opt-in as off by default", async () => {
    const { calls } = await runRestore(report([]));
    assert.equal(calls.at(-1)!.args.install_scoop, false);
  });

  it("offers to analyze failures, and sends the assistant only the failed items", async () => {
    const { page } = await runRestore(report([{ name: "Obscure Tool", hint: "", reason: "no source" }]));
    const stub = (globalThis as unknown as { __stub: { diagnosis: unknown; calls: { cmd: string; args: { failures: { area: string; label: string }[]; manual: unknown[] } }[] } }).__stub;
    stub.diagnosis = {
      fixes: [{ item: "Obscure Tool (Choco obscure-tool)", action: "manual", manager: null, url: null, silent_args: null, steps: "Download it from the vendor", reason: "not packaged" }],
      unaddressed: [],
      summary: "",
      steps: 2,
      truncated: false,
    };
    const ask = page.find((e) => e.tag === "button" && e.textContent === "Analyze failures")!;
    assert.ok(ask, "the button is on the report");
    ask.click();
    await flush();
    const sent = stub.calls.find((c) => c.cmd === "agent_diagnose")!.args;
    assert.deepEqual(sent.failures.map((f) => [f.area, f.label]), [["packages", "Obscure Tool (Choco obscure-tool)"]]);
    assert.equal(sent.manual.length, 1);
    assert.match(page.textContent, /Download it from the vendor/);
    assert.match(page.textContent, /Nothing was installed or changed/);
  });

  it("has no analysis button when nothing failed", async () => {
    const clean = { ...report([]), packages: [{ label: "Git", status: "done", detail: "", attempts: 1 }] } as PipelineReport;
    const { page } = await runRestore(clean);
    assert.equal(page.find((e) => e.tag === "button" && e.textContent === "Analyze failures"), undefined);
  });
});
