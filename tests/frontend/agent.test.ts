import assert from "node:assert/strict";
import { beforeEach, describe, it } from "node:test";
import { FakeEl, flush, installFakeDom } from "./fake-dom.ts";
import type { BackupSuggestion, DiagnoseResult, DirectoryNode, InstalledApp, PipelineReport, Pick } from "../../src/types.ts";

installFakeDom();
const agent = await import("../../src/agent.ts");
const apps = await import("../../src/apps.ts");
const storage = await import("../../src/storage.ts");
const step1 = await import("../../src/step1.ts");

type Stub = { calls: { cmd: string; args: unknown }[]; suggestion: unknown; diagnosis: unknown; connection: unknown; config: unknown; folders: Record<string, DirectoryNode>; apps: InstalledApp[] };
const stub = () => (globalThis as unknown as { __stub: Stub }).__stub;
const calls = (cmd: string) => stub().calls.filter((c) => c.cmd === cmd);
const buttonLabelled = (root: FakeEl, label: string) => root.find((e) => e.tag === "button" && e.textContent === label)!;
const boxes = (root: FakeEl) => root.all().filter((e) => e.tag === "input" && e.type === "checkbox");
const pick = (kind: "app" | "folder", name: string, reason = "because"): Pick => ({ kind, name, reason });

const suggestion = (over: Partial<BackupSuggestion> = {}): BackupSuggestion => ({
  include: [pick("app", "Git", "your settings"), pick("folder", "/home/bob/Documents", "your documents")],
  exclude: [pick("folder", "/home/bob/project/node_modules", "can be downloaded again")],
  summary: "Keep settings and documents.",
  steps: 4,
  truncated: false,
  ...over,
});

describe("assistant: suggest what to keep", () => {
  let box: FakeEl;
  let applied: { include: Pick[]; exclude: Pick[] }[];
  beforeEach(() => {
    installFakeDom();
    applied = [];
    box = agent.createSuggestBox(async (include, exclude) => {
      applied.push({ include, exclude });
      return { notes: [`${include.length + exclude.length} entries applied`] };
    }) as unknown as FakeEl;
  });

  it("shows the proposal with its reasons and changes nothing until the person applies it", async () => {
    stub().suggestion = suggestion();
    const ask = buttonLabelled(box, "Suggest what to keep");
    ask.click();
    assert.equal(ask.disabled, true, "busy while the model works");
    await flush();
    const text = box.textContent;
    for (const s of ["Git", "your settings", "/home/bob/Documents", "node_modules", "can be downloaded again", "Keep settings and documents."]) assert.ok(text.includes(s), s);
    assert.equal(boxes(box).length, 3);
    assert.ok(boxes(box).every((b) => b.checked));
    assert.equal(applied.length, 0, "nothing is applied by asking");
    assert.equal(calls("agent_suggest_backup").length, 1);
    assert.equal(ask.disabled, false);
  });

  it("applies only the entries the person left ticked", async () => {
    stub().suggestion = suggestion();
    buttonLabelled(box, "Suggest what to keep").click();
    await flush();
    const [, documents] = boxes(box);
    documents.click(); // untick "Documents"
    buttonLabelled(box, "Apply the checked entries").click();
    await flush();
    assert.equal(applied.length, 1);
    assert.deepEqual(applied[0].include.map((p) => p.name), ["Git"]);
    assert.deepEqual(applied[0].exclude.map((p) => p.name), ["/home/bob/project/node_modules"]);
    assert.ok(box.textContent.includes("2 entries applied"));
  });

  it("explains a failure and offers nothing to apply", async () => {
    stub().suggestion = new Error("cannot connect to 127.0.0.1:11434. Is the model server running?");
    buttonLabelled(box, "Suggest what to keep").click();
    await flush();
    assert.ok(box.textContent.includes("could not make a suggestion") && box.textContent.includes("model server running"));
    assert.equal(box.find((e) => e.textContent === "Apply the checked entries"), undefined);
    assert.equal(buttonLabelled(box, "Suggest what to keep").disabled, false, "can try again");
    assert.equal(applied.length, 0);
  });

  it("tells the person when the model ran out of steps", async () => {
    stub().suggestion = suggestion({ truncated: true });
    buttonLabelled(box, "Suggest what to keep").click();
    await flush();
    assert.ok(box.textContent.includes("ran out of steps"));
  });

  it("can cancel the running request", async () => {
    stub().suggestion = suggestion();
    buttonLabelled(box, "Suggest what to keep").click();
    const cancel = buttonLabelled(box, "Cancel");
    assert.equal(cancel.hidden, false);
    cancel.click();
    await flush();
    assert.equal(calls("cancel_job").length, 1);
    assert.equal(cancel.hidden, true, "hidden again once the request ended");
  });
});

const report = (over: Partial<PipelineReport> = {}): PipelineReport =>
  ({
    dry_run: false,
    source_os: "windows",
    target_os: "windows",
    gate: { chunks_verified: 1, bytes_verified: 1, boot_files_verified: 0, legacy_unchecked: false },
    files: [{ label: "Docs", target: "x", status: "failed", files_written: 0, files_kept: 0, files_filtered: 0, detail: "disk full", skipped: [] }],
    registry: [],
    boot: { result: "failed", detail: "EFI not mounted" },
    packages: [
      { label: "Notepad++", status: "failed", detail: "winget: not found", attempts: 3 },
      { label: "Git", status: "done", detail: "", attempts: 1 },
    ],
    extensions: [],
    manual: [{ name: "Obscure Tool", reason: "no source", hint: "winget" }],
    warnings: [],
    ...over,
  }) as unknown as PipelineReport;

describe("assistant: analyze failures", () => {
  beforeEach(() => installFakeDom());

  it("turns a report into the failed items and the manual list only", () => {
    const i = agent.issuesFromReport(report());
    assert.deepEqual(i.failures, [
      { area: "files", label: "Docs", detail: "disk full" },
      { area: "packages", label: "Notepad++", detail: "winget: not found" },
      { area: "boot", label: "Boot guard", detail: "EFI not mounted" },
    ]);
    assert.deepEqual(i.manual.map((m) => m.name), ["Obscure Tool"]);
    assert.deepEqual(agent.issuesFromReport(report({ files: [], packages: [], boot: { result: "recovered" }, manual: [] })), { failures: [], manual: [] });
  });

  it("writes each kind of fix as a sentence", () => {
    const f = (over: object) => ({ item: "X", action: "manual", manager: null, url: null, silent_args: null, steps: null, reason: "", ...over }) as never;
    assert.equal(agent.fixSentence(f({ action: "use_manager", manager: "scoop" })), "Install it with scoop.");
    assert.ok(agent.fixSentence(f({ action: "portable" })).includes("portable"));
    assert.equal(agent.fixSentence(f({ action: "direct_url", url: "https://x.example/a.exe", silent_args: "/S" })), "Download the installer from https://x.example/a.exe and run it with /S.");
    assert.equal(agent.fixSentence(f({ action: "manual", steps: "Open the vendor site" })), "Open the vendor site");
  });

  const diagnosis = (): DiagnoseResult => ({
    fixes: [
      { item: "Notepad++", action: "use_manager", manager: "scoop", url: null, silent_args: null, steps: null, reason: "not on winget" },
      { item: "Obscure Tool", action: "direct_url", manager: null, url: "https://vendor.example/setup.exe", silent_args: "/S", steps: null, reason: "vendor installer" },
    ],
    unaddressed: ["Docs"],
    summary: "Two fixes.",
    steps: 3,
    truncated: false,
  });

  it("lists a fix per item as advice, flags links to check, and installs nothing", async () => {
    stub().diagnosis = diagnosis();
    const box = agent.createDiagnoseBox(() => agent.issuesFromReport(report())) as unknown as FakeEl;
    buttonLabelled(box, "Analyze failures").click();
    await flush();
    const text = box.textContent;
    for (const s of ["Notepad++", "Install it with scoop.", "not on winget", "https://vendor.example/setup.exe", "check the link yourself", "No suggestion for: Docs", "Nothing was installed or changed"]) assert.ok(text.includes(s), s);
    // What was sent: the failures, not the whole report.
    const sent = calls("agent_diagnose")[0].args as { failures: unknown[]; manual: unknown[] };
    assert.equal(sent.failures.length, 3);
    assert.equal(sent.manual.length, 1);
    assert.equal(calls("start_auto_restore").length, 0);
    assert.equal(box.find((e) => e.tag === "button" && /apply|install/i.test(e.textContent)), undefined, "there is no button that acts on a fix");
  });

  it("does not ask the model when nothing failed", async () => {
    const box = agent.createDiagnoseBox(() => ({ failures: [], manual: [] })) as unknown as FakeEl;
    buttonLabelled(box, "Analyze failures").click();
    await flush();
    assert.ok(box.textContent.includes("nothing to analyze"));
    assert.equal(calls("agent_diagnose").length, 0);
  });

  it("shows the reason when the assistant fails", async () => {
    stub().diagnosis = new Error("the model server answered HTTP 500: out of memory");
    const box = agent.createDiagnoseBox(() => agent.issuesFromReport(report())) as unknown as FakeEvent;
    buttonLabelled(box as unknown as FakeEl, "Analyze failures").click();
    await flush();
    assert.ok((box as unknown as FakeEl).textContent.includes("out of memory"));
  });
});
type FakeEvent = FakeEl;

describe("assistant settings", () => {
  const input = (box: FakeEl, label: string) => box.find((e) => e.attrs["aria-label"] === label)!;
  let box: FakeEl;
  beforeEach(async () => {
    installFakeDom();
    stub().config = { base_url: "http://127.0.0.1:1234/v1", model: "qwen2.5:7b", api_key: "••••••••", timeout_secs: 90, allow_remote: false };
    box = agent.createAssistantSettings() as unknown as FakeEl;
    await flush();
  });

  it("shows the saved settings and never the saved key", () => {
    assert.equal(input(box, "Server address").value, "http://127.0.0.1:1234/v1");
    assert.equal(input(box, "Model").value, "qwen2.5:7b");
    assert.equal(input(box, "Time limit in seconds").value, "90");
    assert.equal(input(box, "API key").value, "");
    assert.ok(input(box, "API key").placeholder.includes("Saved"));
  });

  it("keeps the saved key unless a new one is typed", async () => {
    buttonLabelled(box, "Save").click();
    await flush();
    assert.equal((calls("save_agent_config")[0].args as { api_key: string }).api_key, "••••••••", "the mask goes back: the backend keeps its key");
    input(box, "API key").enter("sk-new");
    buttonLabelled(box, "Save").click();
    await flush();
    assert.equal((calls("save_agent_config")[1].args as { api_key: string }).api_key, "sk-new");
    assert.ok(box.textContent.includes("Saved."));
  });

  it("removes the key on request", async () => {
    buttonLabelled(box, "Remove saved key").click();
    buttonLabelled(box, "Save").click();
    await flush();
    assert.equal((calls("save_agent_config")[0].args as { api_key: string }).api_key, "");
  });

  it("tests the form's values and offers the models it found", async () => {
    stub().connection = { ok: true, message: "Connected. 2 model(s) available; choose one.", models: ["a", "b"], model_found: null };
    input(box, "Server address").enter("http://localhost:11434/v1");
    buttonLabelled(box, "Test connection").click();
    await flush();
    assert.equal((calls("test_agent_connection")[0].args as { base_url: string }).base_url, "http://localhost:11434/v1");
    assert.ok(box.textContent.includes("Connected."));
    assert.deepEqual(box.all().filter((e) => e.tag === "option").map((o) => o.value), ["a", "b"]);
    stub().connection = { ok: false, message: "203.0.113.5 is not a local address.", models: [], model_found: null };
    buttonLabelled(box, "Test connection").click();
    await flush();
    assert.ok(box.textContent.includes("not a local address"));
  });

  it("warns before a server that is not on this computer is allowed", () => {
    const warning = box.find((e) => e.textContent.includes("is sent to that server"))!;
    assert.equal(warning.hidden, true);
    box.find((e) => e.tag === "input" && e.type === "checkbox")!.click();
    assert.equal(warning.hidden, false);
  });
});

describe("applying an approved suggestion in step 1", () => {
  const app = (name: string): InstalledApp =>
    ({ name, version: null, publisher: null, install_location: null, estimated_size_bytes: null, hive: "HKLM", registry_key: name, winget_id: null, install_source: "manual", scoop_id: null, choco_id: null, package_id: null, profile_paths: [] }) as InstalledApp;
  const folder = (path: string): DirectoryNode => ({ path, name: path, is_dir: true, size_bytes: 10, file_count: 2, has_subdirs: false, system_managed: false, skipped_entries: 0, children: [] });

  beforeEach(async () => {
    installFakeDom();
    stub().apps = [app("Git"), app("Firefox"), app("Zed")];
    stub().folders = { "/home/bob/Documents": folder("/home/bob/Documents") };
    apps.mountApps(new FakeEl("div") as unknown as HTMLElement, () => {});
    await storage.mountStorage(new FakeEl("div") as unknown as HTMLElement, () => {});
    await storage.setFolderSelected("/home/bob/Documents", false); // the folder state outlives a test
    await flush();
  });
  const names = () => apps.selectedApps().map((a) => a.name);

  it("selects and unselects the named apps and folders, and reports what it could not do", async () => {
    apps.applySelection([], ["Git", "Firefox", "Zed"]);
    assert.deepEqual(names(), []);
    const r = await step1.applySuggestion(
      [pick("app", "git"), pick("app", "Not Installed"), pick("folder", "/home/bob/Documents"), pick("folder", "/home/bob/missing")],
      [pick("app", "Zed")],
    );
    assert.deepEqual(names(), ["Git"], "case-insensitive match; excluded apps stay unselected");
    assert.deepEqual(storage.selectedPaths(), ["/home/bob/Documents"]);
    const text = r.notes.join("");
    assert.ok(text.includes("Apps: 1 selected"), text);
    assert.ok(text.includes("Not Installed"), text);
    assert.ok(text.includes("/home/bob/missing"), text);
    assert.ok(text.includes("Folders: 1 updated"), text);
  });

  it("an excluded folder is removed from the selection", async () => {
    await step1.applySuggestion([pick("folder", "/home/bob/Documents")], []);
    assert.equal(storage.selectedPaths().length, 1);
    await step1.applySuggestion([], [pick("folder", "/home/bob/Documents")]);
    assert.deepEqual(storage.selectedPaths(), []);
  });

  it("says so when there was nothing to change", async () => {
    apps.applySelection(["Git"], []);
    const r = await step1.applySuggestion([pick("app", "Git")], []);
    assert.deepEqual(r.notes, ["Nothing needed to change."]);
  });
});
