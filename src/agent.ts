// The local assistant in the window (ADL-0017): its settings, the "suggest what to keep" box of step 1
// and the "analyze failures" box of step 4.
//
// The assistant only ever returns proposals. Nothing here changes a backup or a restore by itself:
// a suggestion is applied only by the person's click, one reviewed entry at a time, and fixes are
// shown as advice. This file knows nothing about the folder tree or the app list; step 1 hands it
// an `apply` function, which keeps it testable.
import { button, el, toggle } from "./dom";
import { agentDiagnose, agentSuggestBackup, cancelJob, getAgentConfig, saveAgentConfig, testAgentConnection } from "./ipc";
import type { AgentConfig, BackupSuggestion, FixProposal, Pick, PipelineReport, RestoreIssues } from "./types";

/** The failed and manual items of a finished restore, in the form the assistant reads. */
export function issuesFromReport(r: PipelineReport): RestoreIssues {
  const failed = (area: string, list: { label: string; status: string; detail: string }[]) =>
    list.filter((o) => o.status === "failed").map((o) => ({ area, label: o.label, detail: o.detail }));
  const failures = [...failed("files", r.files), ...failed("registry", r.registry), ...failed("packages", r.packages), ...failed("extensions", r.extensions)];
  if (r.boot.result === "failed") failures.push({ area: "boot", label: "Boot guard", detail: String(r.boot.detail ?? "") });
  return { failures, manual: r.manual ?? [] };
}

/** One proposed fix as a sentence. */
export function fixSentence(f: FixProposal): string {
  switch (f.action) {
    case "use_manager":
      return `Install it with ${f.manager ?? "another package manager"}.`;
    case "portable":
      return "Copy its folder from the backup and run it from there (portable).";
    case "direct_url":
      return `Download the installer from ${f.url ?? "the vendor"}${f.silent_args ? ` and run it with ${f.silent_args}` : ""}.`;
    default:
      return f.steps ?? "Install it by hand.";
  }
}

// ---- Settings ---------------------------------------------------------------------------------

function field(label: string, input: HTMLElement, hint = ""): HTMLElement {
  const wrap = el("label", "agent-field");
  wrap.append(el("span", "agent-label", label), input);
  if (hint) wrap.append(el("span", "hint small", hint));
  return wrap;
}

/** The settings form: server address, model, key, time limit, and a connection test. */
export function createAssistantSettings(): HTMLElement {
  const box = el("details", "agent-settings");
  box.append(el("summary", "", "Local assistant settings"));
  const intro = el("p", "hint", "A model running on this computer (Ollama, LM Studio or llama.cpp) can suggest what to keep and explain failed installs. It only makes suggestions; nothing is changed without your approval.");

  const url = el("input", "field");
  url.setAttribute("aria-label", "Server address");
  const model = el("input", "field");
  model.setAttribute("aria-label", "Model");
  model.setAttribute("list", "agent-models");
  const models = el("datalist");
  models.id = "agent-models";
  const key = el("input", "field");
  key.type = "password";
  key.setAttribute("aria-label", "API key");
  key.placeholder = "Not needed for local servers";
  const limit = el("input", "field");
  limit.type = "number";
  limit.setAttribute("aria-label", "Time limit in seconds");
  let remote = false;
  const remoteToggle = toggle("Allow a server that is not on this computer", false, (on) => {
    remote = on;
    warn.hidden = !on;
  }, "Off by default. Only plain http:// works.");
  const warn = el("p", "alert alert-caution small", "Everything the assistant reads (your app list, folder names, error messages) is sent to that server. Use this only on a network you trust.");
  warn.hidden = true;

  const status = el("p", "hint small");
  status.setAttribute("role", "status");
  let loaded: AgentConfig | null = null;
  const current = (): AgentConfig => ({
    base_url: url.value.trim(),
    model: model.value.trim(),
    // The mask means "keep the saved key"; an empty box removes it.
    api_key: key.value === "" && loaded?.api_key ? loaded.api_key : key.value,
    timeout_secs: Number(limit.value) || 60,
    allow_remote: remote,
  });
  const show = (c: AgentConfig) => {
    loaded = c;
    url.value = c.base_url;
    model.value = c.model;
    key.value = "";
    key.placeholder = c.api_key ? "Saved (leave empty to keep it)" : "Not needed for local servers";
    limit.value = String(c.timeout_secs);
    remote = c.allow_remote;
    const checkbox = remoteToggle.querySelector("input");
    if (checkbox) checkbox.checked = remote;
    clearKey.hidden = !c.api_key;
    warn.hidden = !remote;
  };

  const clearKey = button("Remove saved key", "btn btn-quiet btn-small", () => {
    if (loaded) loaded.api_key = null;
    key.value = "";
    clearKey.hidden = true;
    status.textContent = "The saved key will be removed when you save.";
  });
  clearKey.hidden = true;
  const save = button("Save", "btn btn-primary btn-small", () => {
    status.textContent = "Saving…";
    saveAgentConfig(current()).then(
      (c) => {
        show(c);
        status.textContent = "Saved.";
      },
      (err) => (status.textContent = `Not saved: ${err}`),
    );
  });
  const test = button("Test connection", "btn btn-small", () => {
    status.textContent = "Connecting…";
    testAgentConnection(current()).then(
      (r) => {
        status.textContent = r.message;
        status.className = `small ${r.ok ? "agent-ok" : "agent-bad"}`;
        models.replaceChildren(
          ...r.models.map((m) => {
            const o = el("option");
            o.value = m;
            return o;
          }),
        );
        if (r.ok && !model.value && r.models.length) model.value = r.models[0];
      },
      (err) => {
        status.textContent = `The test failed: ${err}`;
        status.className = "small agent-bad";
      },
    );
  });
  const actions = el("div", "field-row");
  actions.append(save, test);
  box.append(
    intro,
    field("Server address", url, "http://127.0.0.1:11434/v1 for Ollama, http://127.0.0.1:1234/v1 for LM Studio"),
    field("Model", model),
    models,
    field("API key (optional)", key),
    clearKey,
    field("Time limit (seconds)", limit),
    remoteToggle,
    warn,
    actions,
    status,
  );
  getAgentConfig().then(show, (err) => (status.textContent = `The settings could not be read: ${err}`));
  return box;
}

// ---- Step 1: suggest what to keep -------------------------------------------------------------

export interface ApplyReport {
  /** Lines for the person: what changed, and what could not be applied. */
  notes: string[];
}

/** Applies the approved entries. Supplied by step 1, which owns the app list and the folder tree. */
export type ApplyFn = (include: Pick[], exclude: Pick[]) => Promise<ApplyReport>;

function pickRow(p: Pick, checked: boolean, onToggle: (on: boolean) => void): HTMLElement {
  const row = el("li", "agent-pick");
  const input = el("input");
  input.type = "checkbox";
  input.checked = checked;
  input.setAttribute("aria-label", p.name);
  input.addEventListener("change", () => onToggle(input.checked));
  const text = el("span", "agent-pick-text");
  text.append(el("span", "agent-pick-name", p.name), el("span", "pill pill-quiet", p.kind), el("span", "row-sub", p.reason));
  row.append(input, text);
  return row;
}

/** "Suggest what to keep": asks, shows the proposal with a checkbox per entry, applies only on click. */
export function createSuggestBox(apply: ApplyFn): HTMLElement {
  const box = el("div", "agent-box");
  const status = el("p", "hint small");
  status.setAttribute("role", "status");
  const result = el("div");
  const ask = button("Suggest what to keep", "btn btn-small", () => void run());
  ask.title = "Asks the local model; nothing is changed until you apply its suggestion";
  const cancel = button("Cancel", "btn btn-quiet btn-small", () => void cancelJob());
  cancel.hidden = true;
  const bar = el("div", "field-row");
  bar.append(ask, cancel);
  box.append(bar, status, result);

  async function run() {
    ask.disabled = true;
    cancel.hidden = false;
    result.replaceChildren();
    status.textContent = "Asking the local model. This can take a minute…";
    try {
      show(await agentSuggestBackup());
    } catch (err) {
      status.textContent = "";
      result.replaceChildren(el("p", "alert alert-bad", `The assistant could not make a suggestion: ${err}. Check the settings below.`));
    }
    ask.disabled = false;
    cancel.hidden = true;
  }

  function show(s: BackupSuggestion) {
    status.textContent = s.truncated ? "The model ran out of steps, so this may be incomplete." : "";
    const keep = new Set(s.include.map((_, i) => i));
    const leave = new Set(s.exclude.map((_, i) => i));
    const panel = el("div", "card agent-result");
    panel.append(el("h3", "", "Suggested selection"));
    if (s.summary) panel.append(el("p", "", s.summary));
    const list = (title: string, picks: Pick[], chosen: Set<number>) => {
      panel.append(el("h4", "group-title", title));
      if (!picks.length) panel.append(el("p", "hint small", "Nothing."));
      const ul = el("ul", "rows");
      picks.forEach((p, i) => ul.append(pickRow(p, true, (on) => (on ? chosen.add(i) : chosen.delete(i)))));
      panel.append(ul);
    };
    list("Keep", s.include, keep);
    list("Leave out", s.exclude, leave);
    const note = el("p", "hint small");
    const go = button("Apply the checked entries", "btn btn-primary btn-small", () => {
      go.disabled = true;
      note.textContent = "Applying…";
      apply(
        s.include.filter((_, i) => keep.has(i)),
        s.exclude.filter((_, i) => leave.has(i)),
      ).then(
        (r) => {
          note.replaceChildren(...r.notes.map((n) => el("span", "agent-note", n)));
          go.disabled = false;
        },
        (err) => {
          note.textContent = `Could not apply: ${err}`;
          go.disabled = false;
        },
      );
    });
    panel.append(el("p", "hint small", "Review the entries, untick any you disagree with, then apply. You can still change the selection afterwards."), go, note);
    result.replaceChildren(panel);
  }
  return box;
}

// ---- Step 4: analyze failures -----------------------------------------------------------------

/** "Analyze failures": asks for a fix per failed item and lists them as advice. Installs nothing. */
export function createDiagnoseBox(issues: () => RestoreIssues): HTMLElement {
  const box = el("div", "agent-box");
  const status = el("p", "hint small");
  status.setAttribute("role", "status");
  const result = el("div");
  const ask = button("Analyze failures", "btn btn-small", () => void run());
  ask.title = "Asks the local model what to try for each failed item; it installs nothing";
  const cancel = button("Cancel", "btn btn-quiet btn-small", () => void cancelJob());
  cancel.hidden = true;
  const bar = el("div", "field-row");
  bar.append(ask, cancel);
  box.append(bar, status, result);

  async function run() {
    const list = issues();
    if (!list.failures.length && !list.manual.length) {
      status.textContent = "Nothing failed, so there is nothing to analyze.";
      return;
    }
    ask.disabled = true;
    cancel.hidden = false;
    result.replaceChildren();
    status.textContent = "Asking the local model. This can take a minute…";
    try {
      const d = await agentDiagnose(list);
      status.textContent = d.truncated ? "The model ran out of steps, so this may be incomplete." : "";
      const panel = el("div", "card agent-result");
      panel.append(el("h3", "", "Suggested fixes"), el("p", "hint small", "These are suggestions. Nothing was installed or changed."));
      const ul = el("ul", "rows");
      for (const f of d.fixes) {
        const row = el("li", "agent-fix");
        row.append(el("strong", "", f.item), el("span", "", fixSentence(f)), el("span", "row-sub", f.reason));
        // A model can get a link wrong: the person has to look at it before using it.
        if (f.action === "direct_url") row.append(el("span", "pill pill-caution", "check the link yourself"));
        ul.append(row);
      }
      panel.append(ul);
      if (d.unaddressed.length) panel.append(el("p", "hint small", `No suggestion for: ${d.unaddressed.join(", ")}`));
      if (d.summary) panel.append(el("p", "hint small", d.summary));
      result.replaceChildren(panel);
    } catch (err) {
      status.textContent = "";
      result.replaceChildren(el("p", "alert alert-bad", `The assistant could not analyze the failures: ${err}. Check its settings in step 1.`));
    }
    ask.disabled = false;
    cancel.hidden = true;
  }
  return box;
}
