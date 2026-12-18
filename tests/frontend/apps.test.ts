import assert from "node:assert/strict";
import { beforeEach, describe, it } from "node:test";
import { FakeEl, flush, installFakeDom } from "./fake-dom.ts";
import type { InstalledApp, InstallSource } from "../../src/types.ts";

const app = (name: string, source: InstallSource, extra: Partial<InstalledApp> = {}): InstalledApp => ({
  name,
  version: "1.0",
  publisher: "Pub",
  install_location: null,
  estimated_size_bytes: null,
  hive: "HKLM",
  registry_key: name,
  winget_id: source === "winget" ? "Pub.App" : null,
  install_source: source,
  scoop_id: source === "scoop" ? "extras/tool" : null,
  choco_id: source === "choco" ? "tool" : null,
  package_id: null,
  profile_paths: [],
  ...extra,
});

installFakeDom();
const apps = await import("../../src/apps.ts");

let list: FakeEl;
let changes = 0;
const rows = () => list.children as FakeEl[];
const rowOf = (name: string) => rows().find((r) => r.textContent.includes(name))!;
const tagOf = (name: string) => rowOf(name).find((e) => e.classes().includes("pill"))!.textContent;
const check = (name: string) => rowOf(name).find((e) => e.tag === "input" && e.type === "checkbox")!;
const portableBox = (name: string) => rowOf(name).byClass("row-check")[0]?.find((e) => e.type === "checkbox");
const urlInput = (name: string) => rowOf(name).find((e) => e.tag === "input" && e.type === "url");
const argsInput = (name: string) => rowOf(name).byClass("row-input").find((e) => e.type !== "url");
const selection = (name: string) => apps.selectedApps().find((a) => a.name === name)!;

async function mount(fixture: InstalledApp[]) {
  installFakeDom();
  (globalThis as unknown as { __stub: { apps: InstalledApp[] } }).__stub.apps = fixture;
  const container = new FakeEl("div");
  changes = 0;
  apps.mountApps(container as unknown as HTMLElement, () => changes++);
  await flush();
  list = container.children[2] as FakeEl;
}

describe("step 1 source tags", () => {
  beforeEach(async () => {
    await mount([
      app("Wing", "winget"),
      app("Scooper", "scoop"),
      app("Chocker", "choco"),
      app("Direct One", "direct"),
      app("Carry", "portable"),
      app("Mystery", "manual", { install_location: String.raw`D:\Tools\Mystery` }),
      app("Mystery NoDir", "manual"),
    ]);
  });

  it("shows the matching tag for every source kind", () => {
    assert.deepEqual(
      ["Wing", "Scooper", "Chocker", "Direct One", "Carry", "Mystery"].map(tagOf),
      ["winget", "scoop", "choco", "direct", "portable", "manual"],
    );
  });

  it("lists apps with an automatic source before manual ones", () => {
    const names = rows().map((r) => r.byClass("row-title")[0].textContent);
    assert.ok(names.findIndex((n) => n.startsWith("Mystery")) > names.findIndex((n) => n.startsWith("Carry")));
  });

  it("offers the portable box and installer link only for apps nothing can install", () => {
    assert.ok(portableBox("Mystery"));
    assert.ok(urlInput("Mystery") && argsInput("Mystery"));
    for (const n of ["Wing", "Scooper", "Chocker"]) assert.equal(urlInput(n), undefined, n);
    // No install folder, so no portable option; the link is still possible.
    assert.equal(portableBox("Mystery NoDir"), undefined);
    assert.ok(urlInput("Mystery NoDir"));
  });
});

describe("step 1 choices reach the backend payload", () => {
  beforeEach(async () => {
    await mount([app("Mystery", "manual", { install_location: String.raw`D:\Tools\Mystery` }), app("Wing", "winget")]);
    check("Mystery").click();
    check("Wing").click();
  });

  it("sends no extras by default", () => {
    assert.deepEqual(selection("Mystery"), { name: "Mystery", version: "1.0", direct_url: null, silent_args: null, portable_path: null, package: null });
    assert.equal(selection("Wing").portable_path, null);
  });

  it("ticking portable switches the tag, sends the folder and drops the link", () => {
    const before = changes;
    portableBox("Mystery")!.click();
    assert.equal(tagOf("Mystery"), "portable");
    assert.equal(selection("Mystery").portable_path, String.raw`D:\Tools\Mystery`);
    assert.equal(selection("Mystery").direct_url, null);
    assert.equal(urlInput("Mystery"), undefined, "link inputs hide while portable");
    assert.ok(changes > before, "the wizard is told (gauge and rail refresh)");
    portableBox("Mystery")!.click();
    assert.equal(tagOf("Mystery"), "manual");
    assert.equal(selection("Mystery").portable_path, null);
  });

  it("a valid https installer link makes it 'direct' and is sent with its switches", () => {
    urlInput("Mystery")!.enter("https://dl.example.com/setup.exe");
    argsInput("Mystery")!.enter(" /VERYSILENT /NORESTART ");
    assert.equal(tagOf("Mystery"), "direct");
    assert.deepEqual(selection("Mystery"), {
      name: "Mystery",
      version: "1.0",
      direct_url: "https://dl.example.com/setup.exe",
      silent_args: "/VERYSILENT /NORESTART",
      portable_path: null,
      package: null,
    });
  });

  it("refuses http links and other file types: nothing is sent, the tag stays manual", () => {
    for (const bad of ["http://dl.example.com/setup.exe", "https://dl.example.com/setup.zip", "https://x.test/a.exe && calc"]) {
      urlInput("Mystery")!.enter(bad);
      assert.equal(tagOf("Mystery"), "manual", bad);
      assert.equal(selection("Mystery").direct_url, null, bad);
    }
  });

  it("an unselected app is not in the payload at all", () => {
    check("Mystery").click();
    assert.deepEqual(apps.selectedApps().map((a) => a.name), ["Wing"]);
  });
});

describe("Linux packages in step 1", () => {
  beforeEach(async () => {
    await mount([
      app("git", "apt", { package_id: "git", hive: "NONE", registry_key: "git" }),
      app("neovim", "pacman", { package_id: "neovim", hive: "NONE" }),
      app("Firefox", "flatpak", { package_id: "org.mozilla.firefox", hive: "NONE" }),
      app("code", "snap", { package_id: "code", hive: "NONE" }),
    ]);
    for (const n of ["git", "neovim", "Firefox", "code"]) check(n).click();
  });

  it("tags every package with its manager and offers no windows-only controls", () => {
    assert.deepEqual(["git", "neovim", "Firefox", "code"].map(tagOf), ["apt", "pacman", "flatpak", "snap"]);
    for (const n of ["git", "Firefox"]) assert.equal(urlInput(n), undefined, n);
  });

  it("sends the manager and package id so the restore can use the right one", () => {
    const pkg = (n: string) => selection(n).package;
    assert.deepEqual(pkg("git"), { pm: "apt", id: "git" });
    assert.deepEqual(pkg("neovim"), { pm: "pacman", id: "neovim" });
    assert.deepEqual(pkg("Firefox"), { pm: "flatpak", id: "org.mozilla.firefox" });
    assert.deepEqual(pkg("code"), { pm: "snap", id: "code" });
    assert.equal(selection("git").portable_path, null);
  });

  it("windows apps carry no package reference", async () => {
    await mount([app("Wing", "winget")]);
    check("Wing").click();
    assert.equal(selection("Wing").package, null);
  });
});
